// Chat row menu visual check, dev only: `bunx vite` then open `/src/dev/session-menu-spaces-fixture.html?sub=project` (`/src/dev/session-menu-spaces-phone.html?sub=space` frames it at 390 px)
// (dark; `&light` for light; `&right` puts the ⋯ where a sidebar row's sits on a phone; `&plain` without the three extra Spaces that crowd `gamma`'s hint; `&sub=project|space|space-multi` opens "Move to project", "Move to space", or "Move to space" then its several-project Space "Work"; `&project=beta` is the chat's
// current project). The real `SessionMenu` on mocked Spaces (4aDay: alpha; Work: alpha, beta, delta; Side: empty; Old: archived) and projects; no engine (discovery `legacy`).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { SessionMenu, type SessionActions } from '@/components/sidebar/SessionItem'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { usePanes, type WorkspaceRecord } from '@/lib/panes'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
const sub = query.get('sub') ?? 'project'
const current = query.get('project') ?? 'beta'

// Projects come from the sessions' labels (`list_sessions`); any other call answers empty.
const LABELS = ['alpha', 'beta', 'gamma', 'delta', 'a-project-with-a-rather-long-name-to-truncate']
const answers: Record<string, () => unknown> = { list_sessions: () => LABELS.map((project, i) => ({ id: `s${i}`, project, title: project, tags: [], here: true, owner: '' })) }
const api = new Proxy({} as Api, { get: (_t, name: string) => (name === 'then' ? undefined : async () => answers[name]?.() ?? []) })
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const space = (id: string, name: string, projects: string[], status: 'active' | 'archived' = 'active'): WorkspaceRecord => ({ id, name, status, projects, layout: null })
usePanes.setState({
  workspaces: [
    { id: 'main', name: 'Main', layout: null, projects: null },
    space('ws-1', '4aDay', ['alpha']),
    space('ws-2', 'Work', ['alpha', 'beta', 'delta', 'a-project-with-a-rather-long-name-to-truncate']),
    space('ws-3', 'Side', []),
    space('ws-4', 'Old', ['gamma'], 'archived'),
  ],
})
// A project in four Spaces overflows the hint: it truncates, the row's title carries the whole text (`&plain` leaves these out).
if (!query.has('plain')) usePanes.setState((s) => ({ workspaces: [...s.workspaces, space('ws-5', 'Reading list', ['gamma']), space('ws-6', 'Quarterly planning', ['gamma']), space('ws-7', 'Hobbies', ['gamma'])] }))

const actions = { move: async () => {}, pin: async () => {}, archive: async () => {}, take: async () => {}, remove: async () => {}, rename: async () => {} } as unknown as SessionActions
const Page = () => (
  <div className={query.has('right') ? 'p-6 pl-52' : 'p-6'}>
    <SessionMenu
      id="s1"
      shown="Release notes draft"
      pinned={false}
      archived={false}
      project={current}
      here
      actions={actions}
      open
      onOpenChange={() => {}}
      confirming={false}
      onConfirmingChange={() => {}}
      onEdit={() => {}}
      trigger={<button type="button" className="rounded border px-2 py-1 text-sm">Release notes draft ⋯</button>}
    />
  </div>
)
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
const index = createRoute({ getParentRoute: () => root, path: '/', component: Page })
const router = createRouter({ routeTree: root.addChildren([index]), history: createMemoryHistory({ initialEntries: ['/'] }) })

// Radix opens a submenu on ArrowRight from its trigger; no pointer needed.
const openSub = (label: string) => {
  const t = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => (m.querySelector('span')?.textContent ?? m.textContent) === label)
  t?.focus()
  t?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }))
}
setTimeout(() => openSub(sub === 'project' ? 'Move to project' : 'Move to space'), 1200)
if (sub === 'space-multi') setTimeout(() => openSub('Work'), 1800)

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
