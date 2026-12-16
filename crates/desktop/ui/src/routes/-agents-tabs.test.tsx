import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeAll, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useConnection } from '@/store/connection'
import { Route as ActivityRoute } from './activity'
import { Route as AgentsIndexRoute } from './agents.index'

vi.mock('@/components/attention/graph/Window', () => ({
  default: () => h('div', { 'data-mock-activity-graph': 'true' }, 'Activity Graph'),
}))
vi.mock('@/components/agents/AgentsView', async (original) => {
  const { SectionBand } = await import('@/components/nav/SectionBand')
  const actual = await original<typeof import('@/components/agents/AgentsView')>()
  return {
    ...actual,
    AgentsView: () => h('article', { 'data-mock-agents': 'true' }, h(SectionBand, { group: 'agents' }), h('div', null, 'Agents Roster')),
  }
})
vi.mock('@/components/sidebar/SearchTrigger', () => ({ SearchTrigger: () => null }))

window.scrollTo = () => {}

let mounted: Root | null = null

beforeAll(async () => {
  for (const r of [ActivityRoute, AgentsIndexRoute]) {
    const comp = r.options.component as { preload?: () => Promise<unknown> } | undefined
    await comp?.preload?.()
  }
}, 30_000)

beforeEach(() => {
  useConnection.getState().setDiscovery({ phase: 'legacy', capabilities: null, document: null, unavailable: new Set() })
})

afterEach(async () => {
  if (mounted) {
    const r = mounted
    mounted = null
    await act(async () => r.unmount())
  }
  document.body.innerHTML = ''
})

function makeRouter(initialPath: string) {
  const rootRoute = createRootRoute({
    component: () => h(SidebarProvider, { defaultOpen: true }, h(Outlet)),
  })
  const agentsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/agents',
    validateSearch: AgentsIndexRoute.options.validateSearch,
    beforeLoad: AgentsIndexRoute.options.beforeLoad,
    component: AgentsIndexRoute.options.component,
  })
  const activityRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/activity',
    component: ActivityRoute.options.component,
  })
  const costsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/costs',
    component: () => h('div', { 'data-mock-costs': 'true' }, 'Costs View'),
  })
  return createRouter({
    routeTree: rootRoute.addChildren([agentsRoute, activityRoute, costsRoute]),
    history: createMemoryHistory({ initialEntries: [initialPath] }),
    defaultPreload: false,
  })
}

async function mountPath(initialPath: string) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const router = makeRouter(initialPath)
  await router.load()
  const host = document.body.appendChild(document.createElement('div'))
  const root = (mounted = createRoot(host))
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(RouterProvider, { router }))))
  })
  return { host, router }
}

test('/activity renders the Agents SectionBand with Activity active and mounts the live graph', async () => {
  const { host } = await mountPath('/activity')
  await act(async () => {
    await Promise.resolve()
  })
  const activeTab = host.querySelector<HTMLButtonElement>('[role="tab"][data-state="active"]')
  expect(activeTab?.getAttribute('aria-label')).toBe('Activity')
  expect(host.querySelector('[role="tab"][aria-label="Costs"]')).not.toBeNull()
  expect(host.querySelector('[role="tab"][aria-label="Agents"]')).not.toBeNull()
  expect(host.querySelector('[data-mock-activity-graph="true"]')).not.toBeNull()
})

test('/agents?tab=costs and /agents?tab=activity redirect to /costs and /activity', async () => {
  const c = await mountPath('/agents?tab=costs')
  expect(c.router.state.location.pathname).toBe('/costs')
  expect(c.host.querySelector('[data-mock-costs="true"]')).not.toBeNull()

  await act(async () => mounted!.unmount())
  mounted = null
  document.body.innerHTML = ''

  const a = await mountPath('/agents?tab=activity')
  expect(a.router.state.location.pathname).toBe('/activity')
  expect(a.host.querySelector('[role="tab"][data-state="active"]')?.getAttribute('aria-label')).toBe('Activity')
})
