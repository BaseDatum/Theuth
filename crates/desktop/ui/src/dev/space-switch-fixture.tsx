// Space switch with a chat open, dev only: `bunx vite` then open `/src/dev/space-switch-fixture.html` (dark; `&light` for light; `&collapsed` starts
// with no sidebar row). The REAL Spaces row + popover, WorkspaceHost (switcher/editor/archive dialogs + registerSpaceNavigate), `/c/$session` and `/workspace`
// routes and StatusBar on a memory router, no engine (discovery `legacy`):
// the pinned chat "SOX year-end evidence" is open in Audit, Alerting is an empty Space, Main has "Main workspace brief". Pick Alerting in the popover
// (click/hover the "Spaces" row, then "Alerting") and it must stay selected with its empty state and no "Switched to Audit · ← Back to Alerting" notice.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { projectsKey } from '@/components/projects/list'
import { StatusBar } from '@/components/status/StatusBar'
import { WorkspaceRow } from '@/components/sidebar/Workspaces'
import { WorkspaceHost } from '@/components/sidebar/WorkspaceSwitcher'
import { SidebarMenu, SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Route as SessionRoute } from '@/routes/c.$session'
import { Route as WorkspaceRoute } from '@/routes/workspace'
import { CHAT, usePanes, type WorkspaceRecord } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))

const SESSIONS = [
  { id: 's-home', project: null, title: 'Main workspace brief', pinned: false, tags: [], here: true, owner: '' },
  { id: 's-sox', project: 'SOX', title: 'SOX year-end evidence', pinned: true, tags: [], here: true, owner: '' },
  { id: 's-pager', project: 'Pager', title: 'Pager rotation review', pinned: false, tags: [], here: true, owner: '' },
]
const SESSION_HISTORY: Record<string, { name: string; project: string | null; user: string; assistant: string }> = {
  's-home': {
    name: 'Main workspace brief',
    project: null,
    user: 'Summarize active work across all spaces.',
    assistant: 'All systems nominal; Audit and On-call have open threads.',
  },
  's-sox': {
    name: 'SOX year-end evidence',
    project: 'SOX',
    user: 'Collect the year-end SOX evidence for the audit binder.',
    assistant: 'Gathered 14 control artifacts; 2 still need a reviewer sign-off.',
  },
  's-pager': {
    name: 'Pager rotation review',
    project: 'Pager',
    user: 'Review the holiday on-call handoff schedule.',
    assistant: 'Primary and secondary rotations are confirmed through Jan 5.',
  },
}
const PROJECTS = [
  { name: 'SOX', description: 'Year-end SOX audit', status: 'active', icon: null, color: 'amber', metadata: {}, implicit: false },
  { name: 'Pager', description: 'On-call rotations', status: 'active', icon: null, color: 'rose', metadata: {}, implicit: false },
]
const archivedProjects: string[] = []

const answers: Record<string, (...args: unknown[]) => unknown> = {
  list_sessions: () => SESSIONS,
  project_list: () => PROJECTS,
  project_update: (name: unknown, _desc: unknown, status: unknown) => {
    const projectName = String(name)
    const entry = PROJECTS.find((p) => p.name === projectName)
    if (entry && typeof status === 'string') entry.status = status
    if (status === 'archived' && !archivedProjects.includes(projectName)) {
      archivedProjects.push(projectName)
      document.documentElement.dataset.archivedProjects = archivedProjects.join(',')
    }
    return entry ?? null
  },
  a2a_status: () => ({ exports: [] }),
  session_cost: () => null,
  load_session: (id: unknown) => {
    const key = String(id ?? 's-sox')
    const meta = SESSION_HISTORY[key] ?? SESSION_HISTORY['s-sox']!
    return {
      kind: 'chat',
      observed: null,
      harness_model: null,
      resume: null,
      running: false,
      model: 'm',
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
active().connection.setState({ api, client: {} as RpcClient, info: { name: 'Studio Mac' } as Info, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })
active().qc.setQueryData(queryKeys.sessions, SESSIONS)
active().qc.setQueryData(projectsKey, PROJECTS)
for (const s of SESSIONS) {
  active().qc.setQueryData(queryKeys.sessionCost(s.id), { total: { returned: [], estimated_for_unavailable: [], unavailable: 0 } })
}

const chatLayout = (id: string): NonNullable<WorkspaceRecord['layout']> => ({
  schema: 1,
  root: { kind: 'panel', id: `panel-${id}`, views: [id], selected: id },
  floating: [],
  hidden: [],
  views: { [id]: { type: CHAT, params: {} } },
})
const space = (id: string, name: string, projects: string[], chat?: string): WorkspaceRecord => ({
  id,
  name,
  status: 'active',
  projects,
  layout: chat ? chatLayout(chat) : null,
})
usePanes.setState({
  workspaces: [
    { id: 'main', name: 'Main', status: 'active', layout: chatLayout('s-home'), projects: null },
    space('ws-audit', 'Audit', ['SOX'], 's-sox'),
    space('ws-alerting', 'Alerting', []),
    space('ws-oncall', 'On-call', ['Pager'], 's-pager'),
  ],
  activeWorkspaceId: 'ws-audit',
  leaves: ['s-sox'],
  focused: 's-sox',
})

const Shell = () => (
  <TooltipProvider>
    <SidebarProvider>
      <WorkspaceHost />
      <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground">
        <div className="flex min-h-0 flex-1">
          <aside className="w-60 shrink-0 border-r border-border-subtle bg-sidebar p-2">
            <SidebarMenu>{!query.has('collapsed') && <WorkspaceRow />}</SidebarMenu>
          </aside>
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
// The real app code-splits `/workspace`: the first navigation waits for its chunk while the old route stays rendered. `&load=<ms>` sets that wait (default 400).
const loadMs = Number(query.get('load') ?? 400)
const workspace = createRoute({
  getParentRoute: () => root,
  path: '/workspace',
  loader: () => new Promise<void>((done) => setTimeout(done, loadMs)),
  component: WorkspaceRoute.options.component,
})
const history = createMemoryHistory({ initialEntries: ['/c/s-sox'] })
const router = createRouter({ routeTree: root.addChildren([chat, workspace]), history })
const routeLog: string[] = [history.location.pathname]
const syncRouteAttrs = () => {
  document.documentElement.dataset.routePath = history.location.pathname
  document.documentElement.dataset.routeLog = routeLog.join(',')
  document.documentElement.dataset.historyLength = String(history.length)
  document.documentElement.dataset.activeSpace = usePanes.getState().activeWorkspaceId
}
history.subscribe(() => {
  routeLog.push(history.location.pathname)
  syncRouteAttrs()
})
usePanes.subscribe(() => {
  document.documentElement.dataset.activeSpace = usePanes.getState().activeWorkspaceId
})
syncRouteAttrs()

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
