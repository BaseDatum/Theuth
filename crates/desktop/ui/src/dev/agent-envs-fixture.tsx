import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet } from '@tanstack/react-router'
import { createRoot } from 'react-dom/client'
import { AgentDetail, type Tab } from '@/components/agents/AgentDetail'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import { receiveComponent } from '@/rpc/bindings/receive'
import { RpcError } from '@/rpc/client'
import { active } from '@/store/engine-scope'

// Dev-only: /src/dev/agent-envs-fixture.html?state=owner|stale|empty|guest|refusal&theme=dark&picker=1
// The agent `ops` carries the environments lock; the engine lists approved prod-read, aws-sandbox, github-ci, staging,
// a draft scratch-draft and an archived old-vpn. `guest` runs the page as a share-link guest (read-only chips);
// `picker` opens "Add environment"; `refusal` picks github-ci and saves into the engine's refusal.
const query = new URLSearchParams(location.search)
const state = query.get('state') ?? 'owner'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
if (state === 'guest') history.replaceState(null, '', '/d')
const ENVIRONMENTS: Record<string, string[] | undefined> = {
  owner: ['prod-read', 'aws-sandbox'],
  refusal: ['prod-read', 'aws-sandbox'],
  guest: ['prod-read', 'aws-sandbox'],
  stale: ['prod-read', 'aws-sandbox', 'old-vpn', 'gone-env'],
  empty: undefined,
}
const row = (name: string, status: 'draft' | 'approved' | 'archived', color: string, title = name) => ({ name, title, color, status, rules: 'normal', guard: 'off', auto_off: null, primitive_counts: {}, checks_passed: null, active_sessions: [], archived: status === 'archived' })
const rows = [row('prod-read', 'approved', 'red'), row('aws-sandbox', 'approved', 'orange'), row('github-ci', 'approved', 'purple'), row('staging', 'approved', 'green'), row('scratch-draft', 'draft', 'neutral'), row('old-vpn', 'archived', 'blue')]
const mk = (name: string, title: string, reports_to: string, extra: object = {}) =>
  receiveComponent('method.roster.output.AgentFile', { name, title, reports_to, model: null, effort: null, tools: 'destructive', mcp: null, budget: { type: 'none' }, capabilities: `${title} work.`, paused: false, proposed_by: null, runs_in: 'any', isolated_memory: false, memory: 'log', streams: 2, body: `${title} charter.`, ...extra } as never)
const files = Object.fromEntries([mk('theuth', 'theuth', 'user'), mk('ops', 'Operations lead', 'theuth', { environments: ENVIRONMENTS[state] })].map((f) => [f.name, f]))
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    let result: unknown
    switch (method) {
      case 'agent_get': result = files[String(params[0])]; break
      case 'agents_list': result = Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: 'idle', desk: null, open_tasks: 0, spent_month: 0 } as never)); break
      case 'agent_put': {
        if (state === 'refusal') throw new RpcError(-32602, 'environments: environment `github-ci` is not approved (it was moved back to draft)')
        const file = params[0] as (typeof files)[string]; files[file.name] = file; result = null; break
      }
      case 'list_environments': result = rows; break
      case 'list_models': case 'list_mcp': case 'tasks_list': case 'list_sessions': case 'list_acp': case 'sandboxes_list': case 'engine_agents_list': result = []; break
      default: throw new Error(`fixture: ${method} not answered`)
    }
    return result as T
  },
})
active().connection.setState({ api, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })
const root = createRootRoute({ component: () => <TooltipProvider><SidebarProvider><div className="flex h-dvh min-w-0 flex-1 flex-col bg-background"><Outlet /></div></SidebarProvider></TooltipProvider> })
const detail = createRoute({ getParentRoute: () => root, path: '/agents/$name/$tab', component: () => { const { name, tab } = detail.useParams(); return <AgentDetail name={name} tab={tab as Tab} /> } })
const router = createRouter({ routeTree: root.addChildren([detail]), history: createMemoryHistory({ initialEntries: ['/agents/ops/runtime'] }) })
createRoot(document.getElementById('root')!).render(<QueryClientProvider client={active().qc}><RouterProvider router={router} /></QueryClientProvider>)

// Drive the one interaction a still can't show: open the picker, or pick github-ci and save into the refusal.
const buttonWith = (text: string) => [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text)
const when = async <T,>(find: () => T | undefined | null): Promise<T> => { for (;;) { const v = find(); if (v) return v; await new Promise((r) => setTimeout(r, 50)) } }
if (query.get('picker') || state === 'refusal') {
  void (async () => {
    await when(() => document.querySelector('[data-env-chip]') && buttonWith('Add environment'))
    await new Promise((r) => setTimeout(r, 300))
    buttonWith('Add environment')!.click()
    if (state !== 'refusal') return
    const github = await when(() => [...document.querySelectorAll<HTMLElement>('[cmdk-item]')].find((i) => i.textContent === 'github-ci'))
    github.click()
    await new Promise((r) => setTimeout(r, 200))
    buttonWith('Save changes')!.click()
  })()
}
