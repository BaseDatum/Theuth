// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
import '../components/settings/test-dom'
import { type AnyRouter, createMemoryHistory, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { describe, expect, test, vi } from 'vitest'
import { InsideTileProvider } from '@/components/tiles/tile-context'
import { routeTree } from '@/routeTree.gen'

// The first import of the whole generated tree is slow.
vi.setConfig({ testTimeout: 30_000 })
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), withCapability: (c: unknown) => c }))
// The real viewer needs an engine; what these tests pin is the routed tree around it.
vi.mock('@/components/artifacts/Viewer', () => ({ Viewer: () => h('article', { 'data-viewer': true }) }))
vi.mock('@/components/hud/queries', () => ({ useMarkShown: () => {} }))

async function land(entry: string): Promise<AnyRouter> {
  // The app's own generated tree, loaded without mounting it: `beforeLoad` redirects run, no component renders.
  const router: AnyRouter = createRouter({ routeTree, history: createMemoryHistory({ initialEntries: [entry] }) } as never)
  await router.load()
  return router
}

describe('/artifacts/$callId is the Viewer alone', () => {
  test('no list route wraps it: the match chain is the root then the viewer route', async () => {
    const router = await land('/artifacts/c1')
    expect(router.state.matches.map((m) => m.routeId)).toEqual(['__root__', '/artifacts/$callId'])
  })

  test.each([
    ['page', (el: ReturnType<typeof h>) => el],
    ['tile', (el: ReturnType<typeof h>) => h(InsideTileProvider, null, el)],
  ])('%s: the route renders the Viewer and no Explorer rail', async (_name, wrap) => {
    const Page = (await import('./artifacts.$callId')).Route.options.component as () => ReturnType<typeof h>
    const host = document.body.appendChild(document.createElement('div'))
    const app = createRoot(host)
    const { RouterProvider, createRootRoute, createRoute } = await import('@tanstack/react-router')
    const root = createRootRoute()
    const page = createRoute({ getParentRoute: () => root, path: '/artifacts/$callId', component: () => wrap(h(Page)) })
    const router = createRouter({ routeTree: root.addChildren([page]), history: createMemoryHistory({ initialEntries: ['/artifacts/c1'] }) })
    await act(async () => app.render(h(RouterProvider, { router })))
    await vi.waitFor(() => expect(host.querySelector('[data-viewer]')).not.toBeNull())
    expect(host.querySelector('aside')).toBeNull()
    expect(host.querySelector('[data-artifacts-list]')).toBeNull()
    await act(async () => app.unmount())
    host.remove()
  })
})

describe('/artifacts is the Library with the Artifacts chip', () => {
  test('redirects to /library?type=artifact, replacing the entry', async () => {
    const router = await land('/artifacts')
    expect(router.state.location.pathname).toBe('/library')
    expect(router.state.location.search).toEqual({ type: 'artifact' })
    expect(router.history.length).toBe(1)
  })

  test('an old ?q= link keeps its text on the way', async () => {
    const router = await land('/artifacts?q=budget')
    expect(router.state.location.pathname).toBe('/library')
    expect(router.state.location.search).toEqual({ type: 'artifact', q: 'budget' })
  })

  test('/library accepts type next to q and sort', async () => {
    const { Route } = await import('./library')
    const validate = Route.options.validateSearch as (s: Record<string, unknown>) => Record<string, unknown>
    expect(validate({ type: 'artifact', q: 'x', sort: 'name' })).toEqual({ type: 'artifact', q: 'x', sort: 'name' })
    expect(validate({ type: '' })).toEqual({})
  })
})
