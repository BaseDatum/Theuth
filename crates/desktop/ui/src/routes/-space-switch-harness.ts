// Shared by the Space-switch tests: a REAL memory router over the real `/c/$session` and `/workspace` routes, the real
// panes store and four seeded Spaces. A test file supplies the `vi.mock`s (RPC, capabilities, pane renderers).
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { type AnyRoute, createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from '@tanstack/react-router'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { expect, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { MAIN_ID } from '@/lib/lens'
import { CHAT, usePanes, type WorkspaceRecord } from '@/lib/panes'
import { registerSpaceNavigate, type SpaceNavigate } from '@/lib/space-route'
import { Route as ChatRoute } from './c.$session'
import { Route as WorkspaceRoute } from './workspace'

export const EMPTY_LAYOUT = { schema: 1 as const, root: null, floating: [], hidden: [], views: {} }

/** A saved layout holding exactly the chat `id`. */
export const chatLayout = (id: string) => ({
  schema: 1 as const,
  root: { kind: 'panel' as const, id: `panel-${id}`, views: [id], selected: id },
  floating: [],
  hidden: [],
  views: { [id]: { type: CHAT, params: {} } },
})

export const space = (id: string, name: string, projects: string[], chat?: string, route?: string): WorkspaceRecord => ({
  id,
  name,
  status: 'active',
  projects,
  environments: [],
  layout: chat ? chatLayout(chat) : { ...EMPTY_LAYOUT },
  ...(route ? { route } : {}),
})

/** Main (chat `s-home`), Audit [SOX] (chat `s-sox`, active), Alerting [] (empty), On-call [Pager] (chat `s-pager`). */
export function seedSpaces(active = 'ws-audit'): void {
  const workspaces: WorkspaceRecord[] = [
    { id: MAIN_ID, name: 'Main', status: 'active', projects: null, environments: [], layout: chatLayout('s-home') },
    space('ws-audit', 'Audit', ['SOX'], 's-sox'),
    space('ws-alerting', 'Alerting', []),
    space('ws-oncall', 'On-call', ['Pager'], 's-pager'),
  ]
  const current = workspaces.find((w) => w.id === active)!
  const chats = current.layout === null ? [] : Object.keys(current.layout.views)
  usePanes.setState({ activeWorkspaceId: active, workspaces, leaves: chats, focused: chats[0] ?? null, ws: null })
}

export const sessionList = (pinned = false) => [
  { id: 's-home', parent: null, project: null, pinned: false },
  { id: 's-sox', parent: null, project: 'SOX', pinned },
  { id: 's-pager', parent: null, project: 'Pager', pinned: false },
]

export async function flush(): Promise<void> {
  for (let i = 0; i < 4; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
  }
}

/** The router has landed (its route chunks load lazily, so the first mount in a file can take a moment). */
export async function settle(router: { state: { status: string } }): Promise<void> {
  await vi.waitFor(() => expect(router.state.status).toBe('idle'), { timeout: 15_000, interval: 20 })
  await flush()
}

export type Mounted = {
  router: ReturnType<typeof build>['router']
  host: HTMLElement
  /** The router location as a string (`/workspace`, `/c/s-pager`, `/tasks`). */
  at(): string
  unmount(): Promise<void>
  /** A reload: the app mounts again, with the same chrome, at the URL the router is on now. */
  remount(): Promise<Mounted>
}

function build(entry: string, chrome: ReactNode, defaultOpen: boolean) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const root = createRootRoute({
    component: () => h(QueryClientProvider, { client: qc }, h(SidebarProvider, { defaultOpen }, chrome, h(Outlet))),
  })
  const chat: AnyRoute = createRoute({ ...ChatRoute.options, getParentRoute: () => root, path: '/c/$session' } as never)
  const workspace: AnyRoute = createRoute({ getParentRoute: () => root, path: '/workspace', component: WorkspaceRoute.options.component } as never)
  const tasks = createRoute({ getParentRoute: () => root, path: '/tasks', component: () => h('div', { 'data-route': 'tasks' }) })
  const router = createRouter({
    routeTree: root.addChildren([chat, workspace, tasks]),
    history: createMemoryHistory({ initialEntries: [entry] }),
  })
  return { router }
}

/**
 * Mount the app's routes at `entry`. `chrome` renders beside the outlet (inside the router and a SidebarProvider);
 * `sidebarOpen` (default true) is the sidebar's initial state; with `registerNavigate` (default) the harness registers the router's navigate itself once mounted, pass `false` to
 * leave that to a mounted `WorkspaceHost`, as in the app.
 */
export async function mountRoutes(
  entry: string,
  o: { chrome?: ReactNode; registerNavigate?: boolean; sidebarOpen?: boolean } = {},
): Promise<Mounted> {
  const { router } = build(entry, o.chrome ?? null, o.sidebarOpen ?? true)
  const host = document.body.appendChild(document.createElement('div'))
  const app = createRoot(host)
  await act(async () => {
    app.render(h(RouterProvider, { router }))
  })
  await settle(router)
  // After the first render: a mounted `WorkspaceHost` registers its own navigate on mount, and the harness's replaces it.
  const unregister = o.registerNavigate === false ? () => {} : registerSpaceNavigate(((opts: unknown) => router.navigate(opts as never)) as SpaceNavigate)
  const at = () => `${router.state.location.pathname}${router.state.location.searchStr ?? ''}`
  const unmount = async () => {
    unregister()
    await act(async () => app.unmount())
    host.remove()
  }
  return {
    router,
    host,
    at,
    unmount,
    async remount() {
      const href = at()
      await unmount()
      return mountRoutes(href, o)
    },
  }
}
