import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet } from '@tanstack/react-router'
import { createRoot } from 'react-dom/client'
import { AgentDetail, type Tab } from '@/components/agents/AgentDetail'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import { receiveComponent } from '@/rpc/bindings/receive'
import { active } from '@/store/engine-scope'

// Dev-only: /src/dev/agent-reports-to-fixture.html?agent=ops&tab=runtime|overview&theme=dark
// Roster: theuth > ops > sre > oncall, theuth > research (paused) > writer. `ops` may not pick sre or oncall.
const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
const mk = (name: string, title: string, reports_to: string, paused = false) =>
  receiveComponent('method.roster.output.AgentFile', { name, title, reports_to, model: null, effort: null, tools: 'destructive', mcp: null, budget: { type: 'none' }, capabilities: `${title} work.`, paused, proposed_by: null, runs_in: 'any', isolated_memory: false, memory: 'log', streams: 2, body: `${title} charter.` } as never)
const files = Object.fromEntries(
  [mk('theuth', 'theuth', 'user'), mk('ops', 'Operations lead', 'theuth'), mk('sre', 'Site reliability', 'ops'), mk('oncall', 'On-call desk', 'sre'), mk('research', 'Researcher', 'theuth', true), mk('writer', 'Technical writer', 'research')].map((f) => [f.name, f]),
)
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    let result: unknown
    switch (method) {
      case 'agent_get': result = files[String(params[0])]; break
      case 'agents_list': result = Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: file.paused ? 'paused' : 'idle', desk: null, open_tasks: 0, spent_month: 0 } as never)); break
      case 'agent_put': { const file = params[0] as (typeof files)[string]; files[file.name] = file; result = null; break }
      case 'list_models': case 'list_mcp': case 'tasks_list': case 'list_sessions': case 'list_acp': case 'sandboxes_list': case 'engine_agents_list': result = []; break
      default: throw new Error(`fixture: ${method} not answered`)
    }
    return result as T
  },
})
active().connection.setState({ api, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })
const root = createRootRoute({ component: () => <TooltipProvider><SidebarProvider><div className="flex h-dvh min-w-0 flex-1 flex-col bg-background"><Outlet /></div></SidebarProvider></TooltipProvider> })
const detail = createRoute({ getParentRoute: () => root, path: '/agents/$name/$tab', component: () => { const { name, tab } = detail.useParams(); return <AgentDetail name={name} tab={tab as Tab} /> } })
const router = createRouter({ routeTree: root.addChildren([detail]), history: createMemoryHistory({ initialEntries: [`/agents/${query.get('agent') ?? 'ops'}/${query.get('tab') ?? 'runtime'}`] }) })
createRoot(document.getElementById('root')!).render(<QueryClientProvider client={active().qc}><RouterProvider router={router} /></QueryClientProvider>)
