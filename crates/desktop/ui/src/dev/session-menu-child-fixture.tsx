// Subagent chat menu visual check, dev only: `bunx vite` then open `/src/dev/session-menu-child-fixture.html` (dark; `?light` for light).
// The real `Panes` workspace holding the subagent chat `qachild` (parent `qa`) whose header carries the real `SessionMenu`
// (⋯, top right), on the macOS desktop shell with this machine's engine; no engine behind it (calls are recorded in
// `window.__calls`). `?parent` shows the parent chat `qa` instead; `?both` seats the parent beside it holding the focus. The ⋯ is pressed by the driver (CDP), not by the page.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { Panes } from '@/components/chat/Panes'
import { SessionMenu } from '@/components/chat/SessionMenu'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { LOCAL, useEngines } from '@/link/engines'
import { usePanes } from '@/lib/panes'
import { useSessions } from '@/store/sessions'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
Object.assign(window, { __TAURI_INTERNALS__: {} })
const chat = query.has('parent') ? 'qa' : 'qachild'
const calls: string[] = []
Object.assign(window, { __calls: calls })

const rows = [
  { id: 'qa', title: 'QA run', here: true, owner: 'me', tags: [], project: 'theuth' },
  { id: 'qachild', title: 'qachild', here: true, owner: 'me', tags: [], parent: 'qa', project: null },
]
const answers: Record<string, (...a: unknown[]) => unknown> = {
  list_sessions: () => rows,
  mesh_status: () => ({ self_id: 'me', self_name: 'This Mac', peers: [] }),
  get_approvals: () => ({ global: true, session: true }),
  get_communication: () => ({ global: true, effective: true, scope: 'owner', alias: null }),
  get_always_ask: () => ({ global: [], session: [], inherited: [] }),
  list_jobs: () => [],
  engine_shell: (_e, shell) => ({ engine: 'me', shell: shell ?? 'main' }),
}
const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then'
      ? undefined
      : async (...a: unknown[]) => {
          if (name === 'engine_shell' || name === 'shell_input') calls.push(`${name} ${JSON.stringify(a)}`)
          return answers[name]?.(...a) ?? []
        },
})
const client = { stream: async (_m: string, _p: unknown[], _u: string, on: (c: unknown) => void) => (queueMicrotask(() => on({ type: 'data', data: 'JCA=' })), async () => {}) } as unknown as RpcClient
active().connection.setState({ api, client, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })
useEngines.setState({ active: LOCAL })
useSessions.setState((s) => ({ sessions: { ...s.sessions, qa: { ...(s.sessions.qa ?? {}) } as never, qachild: { ...(s.sessions.qachild ?? {}), parent: 'qa' } as never } }))

const Pane = ({ id }: { id: string }) =>
  id === chat
    ? h('div', { className: 'flex h-full flex-col' }, h('div', { className: 'flex h-[52px] items-center justify-between border-b px-3 text-sm font-medium' }, chat, h(SessionMenu, { session: chat })), h('div', { className: 'p-4 text-sm text-fg-secondary' }, 'chat body'))
    : h('div', { className: 'p-4 text-sm' }, id)
const Page = () => h(Panes, { session: chat, kinds: ['jobs', 'prompt', 'view'], render: (id: string) => h(Pane, { id }) })
const root = createRootRoute({
  component: () => h(TooltipProvider, null, h(SidebarProvider, null, h('div', { className: 'flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground' }, h(Outlet)))),
})
const index = createRoute({ getParentRoute: () => root, path: '/', component: Page })
const c = createRoute({ getParentRoute: () => root, path: '/c/$session', component: Page })
const terminal = createRoute({ getParentRoute: () => root, path: '/terminal/$engine/$shell', component: Page })
const router = createRouter({ routeTree: root.addChildren([index, c, terminal]), history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(h(StrictMode, null, h(QueryClientProvider, { client: active().qc }, h(RouterProvider, { router }))))
// `?both`: the parent chat sits beside, and holds the focus, while the menu is the subagent's.
if (query.has('both')) {
  const wait = setInterval(() => {
    if (!usePanes.getState().ws) return
    clearInterval(wait)
    usePanes.getState().place('qachild', 'qa', 'left')
    usePanes.getState().focus('qa')
  }, 100)
}
setTimeout(() => Object.assign(window, { __ready: true }), 1500)
