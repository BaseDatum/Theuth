// Live proof, dev only: `bunx vite` then open `/src/dev/session-location-fixture.html` (`?theme=dark`). A helper `sc-oauth`
// was spawned by the theuth desk on machine 333 with agent "sky-cloud": its record is the proxy row on 333, it RUNS on
// sky-cloud. The REAL sidebar subagent row (`AgentTree`), chat `Header` and `Composer` against a stub engine: all three
// name sky-cloud, through `lib/session-location`. The record's engine (333) is only in the chip's hover.
import '@/openui-devtools-off'
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { Composer } from '@/components/chat/Composer'
import { Header } from '@/components/chat/Header'
import { modelRequirements } from '@/components/chat/requirements'
import { AgentTree } from '@/components/sidebar/AgentTree'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const HUB = 'engine-333'
const CLOUD = 'engine-sky-cloud'
const XEUS = 'engine-xeus'
const DESK = '00000000-0000-4000-8000-0000000c0de0'
const KID = '01a2564c-77ec-775f-ae7f-89428b6cf17b'
const mesh = {
  self_id: HUB,
  self_name: '333',
  peers: [
    { id: CLOUD, name: 'sky-cloud', reachable: true },
    { id: XEUS, name: 'xeus', reachable: true },
  ],
  stats: [],
}
const base = { created_at: '2026-12-08T10:00:00Z', updated_at: '2026-12-08T10:05:00Z', epoch: 4, here: true, owner: HUB, running: true, kind: 'chat', memory: 'epochs', retention: 'durable', tags: [], archived: false, pinned: false }
const rows = [
  { ...base, id: DESK, title: 'theuth desk', name: null, parent: null, agent: null, model: 'anthropic/claude-opus-4-8' },
  { ...base, id: KID, title: 'sc-oauth', name: 'sc-oauth', parent: DESK, agent: 'sky-cloud', model: 'sky-cloud', remote_engine: CLOUD },
]
const agents = [receiveComponent('method.agent.output.AgentInfo', { id: KID, parent: DESK, depth: 1, name: 'sc-oauth', agent: 'sky-cloud', model: 'anthropic/claude-sonnet-5-5', state: { state: 'running' }, started_at: '2026-12-08T10:00:00Z', finished_at: null, last: '' })]

const ok = <T,>(v: T) => Promise.resolve(v)
const info = { default_model: 'anthropic/claude-opus-4-8', default_effort: 'high', favorite_models: [] as string[] }
const stub: Record<string, (...a: never[]) => Promise<unknown>> = {
  info: () => ok(info),
  list_sessions: () => ok(rows),
  list_agents: () => ok(agents),
  mesh_status: () => ok(mesh),
  list_models: () => ok([]),
  list_skills: () => ok([]),
}
const api = new Proxy(stub as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof stub)[name] ?? (async () => (name.startsWith('list_') ? [] : null)),
})
const methods = [...modelRequirements.methods, 'list_sessions', 'list_agents', 'mesh_status', 'list_skills', 'subscribe_topics', 'unsubscribe_topics']
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
} as never
active().connection.setState({ api, client: {} as RpcClient, info: info as never, discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() } })
useSessions.getState().ensure(KID)
useSessions.setState((s) => ({ sessions: { ...s.sessions, [KID]: { ...s.sessions[KID]!, agent: 'sky-cloud', model: 'sky-cloud', title: 'sc-oauth' } } }))

function Fixture() {
  return (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh w-full bg-background">
          <aside className="flex w-[280px] shrink-0 flex-col gap-1 border-r border-border-subtle bg-sidebar p-2">
            <span className="px-2 py-1 text-xs font-medium text-fg-tertiary">theuth desk · 333</span>
            <AgentTree session={DESK} active={KID} />
          </aside>
          <main className="flex min-w-0 flex-1 flex-col">
            <Header session={KID} />
            <div className="flex-1" />
            <div className="px-6 pb-6">
              <Composer session={KID} pane={null} />
            </div>
          </main>
        </div>
      </SidebarProvider>
    </TooltipProvider>
  )
}

const router = createRouter({ routeTree: createRootRoute({ component: Fixture }), history: createMemoryHistory() })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
