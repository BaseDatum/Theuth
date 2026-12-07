// Space switch with a chat open, dev only: `bunx vite` then open `/src/dev/space-switch-fixture.html` (dark; `&light` for light; `&collapsed` starts
// with no sidebar row). The REAL Spaces row + popover, `/c/$session` and `/workspace` routes and StatusBar on a memory router, no engine (discovery `legacy`):
// the pinned chat "SOX year-end evidence" is open in Audit, Alerting is an empty Space. Pick Alerting in the popover (click the "Spaces" row, then "Alerting")
// and it must stay selected with its empty state and no "Switched to Audit · ← Back to Alerting" notice.
import '@/styles.css'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { StatusBar } from '@/components/status/StatusBar'
import { WorkspaceRow } from '@/components/sidebar/Workspaces'
import { SidebarMenu, SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Route as SessionRoute } from '@/routes/c.$session'
import { Route as WorkspaceRoute } from '@/routes/workspace'
import { usePanes, type WorkspaceRecord } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))

const SESSIONS = [
  { id: 's-sox', project: 'SOX', title: 'SOX year-end evidence', pinned: true, tags: [], here: true, owner: '' },
  { id: 's-pager', project: 'Pager', title: 'Pager rotation review', pinned: false, tags: [], here: true, owner: '' },
]
const answers: Record<string, () => unknown> = { list_sessions: () => SESSIONS, a2a_status: () => ({ exports: [] }), session_cost: () => null, load_session: () => ({
    kind: 'chat', observed: null, harness_model: null, resume: null, running: false, model: 'm', effort: null, queued: [], undone: 0, agent: null, name: 'SOX year-end evidence', parent: null,
    skills: [], harness_commands: [], context_revision: '1', context_editable: true, context_reason: null, context_estimate: null, settled: true, todos: null, communication: null, project: 'SOX', retention: 'durable',
    history: [
      { context: null, peer: null, role: 'user', text: 'Collect the year-end SOX evidence for the audit binder.', turn: 1 },
      { context: null, peer: null, role: 'assistant', text: 'Gathered 14 control artifacts; 2 still need a reviewer sign-off.', turn: 1 },
    ],
    first_seq: 1, more: false,
  }),
  list_agents: () => [], list_terminals: () => [], list_reminders: () => [], get_todos: () => ({ version: 1, source: 'native', items: [] }), get_always_ask: () => ({ global: [], session: [], inherited: [] }), mesh_status: () => ({ self_id: 'self', peers: [] }) }
const api = new Proxy({} as Api, { get: (_t, name: string) => (name === 'then' ? undefined : async () => {
      if (name in answers) return answers[name]!()
      throw new Error(`no engine: ${name}`)
    }) })
active().connection.setState({ api, client: {} as RpcClient, info: { name: 'Studio Mac' } as Info, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })
active().qc.setQueryData(queryKeys.sessions, SESSIONS)
active().qc.setQueryData(queryKeys.sessionCost('s-sox'), { total: { returned: [], estimated_for_unavailable: [], unavailable: 0 } })

const space = (id: string, name: string, projects: string[]): WorkspaceRecord => ({ id, name, status: 'active', projects, layout: null })
usePanes.setState({
  workspaces: [{ id: 'main', name: 'Main', layout: null, projects: null }, space('ws-audit', 'Audit', ['SOX']), space('ws-alerting', 'Alerting', []), space('ws-oncall', 'On-call', ['Pager'])],
  activeWorkspaceId: 'ws-audit',
  leaves: ['s-sox'],
  focused: 's-sox',
})

const Shell = () => (
  <TooltipProvider>
    <SidebarProvider>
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
const router = createRouter({ routeTree: root.addChildren([chat, workspace]), history: createMemoryHistory({ initialEntries: ['/c/s-sox'] }) })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={new QueryClient()}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
