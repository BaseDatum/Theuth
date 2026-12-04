import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeAll, beforeEach, expect, test, vi } from 'vitest'
import { InsideTileProvider } from '@/components/tiles/tile-context'
import { TooltipProvider } from '@/components/ui/tooltip'
import { costCallsFixture, costsFixture, limitsFixture } from '@/dev/costs-fixture'
import { CostsPrefetch, refreshCosts } from '@/lib/costs/queries'
import { validateCostsSearch } from '@/lib/costs/search'
import type * as Rpc from '@/lib/rpc'
import { Route as CostsRoute } from '@/routes/costs'
import { useConnection } from '@/store/connection'
import { dispatch } from '@/store/sessions'
import { ResidentCtx } from './Resident'

const env = vi.hoisted(() => ({ api: {} as Record<string, unknown> }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => env.api }))
vi.mock('@/components/ui/sidebar', () => ({ useSidebar: () => ({ open: true, isMobile: false, toggleSidebar: () => undefined }) }))
vi.mock('@/components/sidebar/SearchTrigger', () => ({ SearchTrigger: () => null }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))

const NOW = Date.parse('2026-11-02T14:25:00Z')

class StubIntersectionObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
Object.assign(globalThis, { IntersectionObserver: StubIntersectionObserver })
window.scrollTo = () => {}

function makeApi(cube = costsFixture(NOW), limits = limitsFixture(NOW)) {
  return {
    cost_cube: vi.fn(async () => cube),
    usage_limits: vi.fn(async () => limits),
    usage_limits_refresh: vi.fn(async () => null),
    cost_calls: vi.fn(async (q: Parameters<typeof costCallsFixture>[1]) => costCallsFixture(cube, q)),
    list_logins: vi.fn(async () => []),
    list_providers: vi.fn(async () => []),
  }
}

function makePaneRouter(initialPath = '/costs') {
  const rootRoute = createRootRoute({
    component: () =>
      h(
        InsideTileProvider,
        null,
        h(ResidentCtx, { value: false }, h('div', { className: 'relative flex min-h-0 min-w-0 flex-1 flex-col' }, h(Outlet))),
      ),
  })
  const costsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/costs',
    validateSearch: validateCostsSearch,
    component: CostsRoute.options.component,
  })
  return createRouter({
    routeTree: rootRoute.addChildren([costsRoute]),
    history: createMemoryHistory({ initialEntries: [initialPath] }),
    defaultPreload: false,
  })
}

async function flush(steps = 10, stepMs = 50) {
  for (let i = 0; i < steps; i++) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(stepMs)
    })
  }
}

let mountedRoot: Root | null = null

beforeAll(async () => {
  // TanStack Router autoCodeSplitting wraps `/costs` in a lazyRouteComponent; warm it up before fake timers and per-test 5s timeouts.
  const comp = CostsRoute.options.component as { preload?: () => Promise<unknown> } | undefined
  await comp?.preload?.()
}, 30_000)

beforeEach(() => {
  vi.useFakeTimers({ now: NOW })
  useConnection.getState().setDiscovery({ phase: 'legacy', capabilities: null, document: null, unavailable: new Set() })
})

afterEach(async () => {
  if (mountedRoot) {
    const r = mountedRoot
    mountedRoot = null
    await act(async () => r.unmount())
  }
  vi.useRealTimers()
  document.body.innerHTML = ''
})

test('Costs mounted inside a workspace pane without prior /costs visit loads the cube, renders all sections, and refreshes', async () => {
  const api = makeApi()
  env.api = api
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const router = makePaneRouter('/costs')
  await router.load()

  const host = document.body.appendChild(document.createElement('div'))
  const root = (mountedRoot = createRoot(host))
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(RouterProvider, { router }))))
  })
  await flush(12, 50)

  expect(api.cost_cube).toHaveBeenCalledTimes(1)
  expect(api.cost_cube).toHaveBeenCalledWith(null)
  expect(api.usage_limits).toHaveBeenCalled()
  expect(api.cost_calls).toHaveBeenCalled()

  const text = host.textContent ?? ''
  expect(text).not.toContain('No model calls recorded yet.')
  for (const heading of [
    'Costs',
    'Spend · 30D',
    'Today',
    'Calls',
    'Tokens',
    'Basis',
    'Spend over time',
    'Usage limits',
    'Claude subscription',
    'By model · 30D',
    'Sessions · 30D',
    'Ledger',
  ]) {
    expect(text).toContain(heading)
  }

  // Refresh in the pane triggers another cube fetch (with epoch/rev from the loaded cube).
  const refreshBtn = Array.from(host.querySelectorAll('button')).find((b) => b.textContent?.includes('Refresh'))
  expect(refreshBtn).toBeDefined()
  await act(async () => {
    refreshBtn!.click()
    await vi.advanceTimersByTimeAsync(50)
  })
  expect(api.cost_cube).toHaveBeenCalledTimes(2)
  expect(api.cost_cube).toHaveBeenLastCalledWith({ epoch: expect.any(String), rev: expect.any(Number) })

  await act(async () => root.unmount())
  mountedRoot = null
})

test('Costs pane shares the cube bridge with a hidden shell CostsPrefetch, receives live deltas, and keeps resident refresh intact on close', async () => {
  const cube = costsFixture(NOW)
  const api = makeApi(cube)
  env.api = api
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const router = makePaneRouter('/costs')
  await router.load()

  const host = document.body.appendChild(document.createElement('div'))
  const root = (mountedRoot = createRoot(host))

  // Step 1: hidden shell CostsPrefetch (user previously visited /costs, then left to a chat workspace).
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(CostsPrefetch, { visible: false })))
  })
  await flush(2, 25)
  expect(api.cost_cube).not.toHaveBeenCalled()

  // Step 2: drop Costs into a pane while the outer route is still away from /costs.
  await act(async () => {
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(TooltipProvider, null, h(CostsPrefetch, { visible: false }), h(RouterProvider, { router })),
      ),
    )
  })
  await flush(12, 50)
  // Shared bridge fetches once (flushes dirty), never double-fetches.
  expect(api.cost_cube).toHaveBeenCalledTimes(1)
  expect(host.textContent).toContain('Spend over time')

  // Step 3: a CostCubeChanged event arrives while the pane is open and shell CostsPrefetch is hidden -> fetches delta immediately.
  await act(async () => {
    dispatch([{ key: 'agent.cost-cube@1', event: { type: 'CostCubeChanged', epoch: cube.epoch, rev: cube.rev + 1 } }])
    await vi.advanceTimersByTimeAsync(50)
  })
  expect(api.cost_cube).toHaveBeenCalledTimes(2)
  expect(api.cost_cube).toHaveBeenLastCalledWith({ epoch: cube.epoch, rev: cube.rev })

  // Step 4: close the pane while shell CostsPrefetch stays mounted -> bridge & refresh stay intact.
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(CostsPrefetch, { visible: false })))
  })
  await act(async () => {
    await refreshCosts(qc, api, false)
  })
  expect(api.cost_cube).toHaveBeenCalledTimes(3)

  await act(async () => root.unmount())
  mountedRoot = null
})
