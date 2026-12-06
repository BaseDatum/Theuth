import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { libraryOriginSearch, rememberLibraryReturn, resetLibraryReturn, validateLibrarySearch } from '@/components/library/origin'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { InsideTileProvider } from '@/components/tiles/tile-context'

const env = vi.hoisted(() => ({ mobile: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => env.mobile, isMobileLayout: () => env.mobile }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
// The record never arrives: the viewer's frame (its back control) is what these tests are about.
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({ get_artifact: () => new Promise(() => {}), list_artifacts: async () => [] }),
}))

import { Viewer } from './Viewer'

let unmount = async () => {}
beforeEach(() => {
  env.mobile = false
})
afterEach(async () => {
  await unmount()
  resetLibraryReturn()
})

async function open(entry: string, { tile = false }: { tile?: boolean } = {}) {
  const root = createRootRoute({
    component: () =>
      h(QueryClientProvider, { client: new QueryClient() },
        h(TooltipProvider, null,
          h(SidebarProvider, null, tile ? h(InsideTileProvider, null, h(Outlet)) : h('div', null, h(LibraryOriginBand), h(Outlet))))),
  })
  const artifact = createRoute({
    getParentRoute: () => root,
    path: '/artifacts/$callId',
    validateSearch: (s: Record<string, unknown>) => libraryOriginSearch(s),
    component: Viewer,
  })
  const library = createRoute({ getParentRoute: () => root, path: '/library', validateSearch: validateLibrarySearch, component: () => h('p', { 'data-page': 'library' }) })
  const router = createRouter({ routeTree: root.addChildren([artifact, library]), history: createMemoryHistory({ initialEntries: [entry] }) })
  const host = document.body.appendChild(document.createElement('div'))
  const app = createRoot(host)
  unmount = async () => {
    await act(async () => app.unmount())
    host.remove()
  }
  await act(async () => app.render(h(RouterProvider, { router })))
  await vi.waitFor(() => expect(host.querySelector('article')).not.toBeNull())
  return { host, router }
}

const backs = (host: HTMLElement) => [...host.querySelectorAll<HTMLAnchorElement>('a[aria-label^="Back to"], [data-library-back-band] a')]
const esc = () => act(async () => void window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })))

describe('the Viewer opened without the Library origin', () => {
  test('desktop: its own back control, never hidden at md, goes to the Library with the Artifacts chip', async () => {
    const { host, router } = await open('/artifacts/c1')
    const [back, ...rest] = backs(host)
    expect(rest).toEqual([])
    expect(back?.getAttribute('aria-label')).toBe('Back to Library')
    expect(back?.className).not.toContain('md:hidden')
    expect(host.querySelector('[data-library-back-band]')).toBeNull()
    await act(async () => back!.click())
    expect(router.state.location.pathname).toBe('/library')
    expect(router.state.location.search).toEqual({ type: 'artifact' })
  })

  test('Esc on a phone goes to the Library with the Artifacts chip', async () => {
    env.mobile = true
    const { router } = await open('/artifacts/c1')
    await esc()
    await vi.waitFor(() => expect(router.state.location.pathname).toBe('/library'))
    expect(router.state.location.search).toEqual({ type: 'artifact' })
  })

  test('in a tile there is no origin band, so the viewer keeps its own back control', async () => {
    const { host } = await open('/artifacts/c1?from=library', { tile: true })
    expect(backs(host).map((a) => a.getAttribute('aria-label'))).toEqual(['Back to Library'])
  })
})

describe('the Viewer opened from the Library (?from=library)', () => {
  test('the shell band is the only back control, and it restores the saved filter', async () => {
    rememberLibraryReturn({ q: 'type:artifact sub:pdf budget', sort: 'name' })
    const { host, router } = await open('/artifacts/c1?from=library')
    const found = backs(host)
    expect(found).toHaveLength(1)
    expect(found[0]?.closest('[data-library-back-band]')).not.toBeNull()
    await act(async () => found[0]!.click())
    expect(router.state.location.pathname).toBe('/library')
    expect(router.state.location.search).toEqual({ q: 'type:artifact sub:pdf budget', sort: 'name' })
  })

  test('Esc on a phone restores the saved filter too', async () => {
    env.mobile = true
    rememberLibraryReturn({ q: 'budget', sort: 'type' })
    const { host, router } = await open('/artifacts/c1?from=library')
    expect(backs(host)).toHaveLength(1)
    await esc()
    await vi.waitFor(() => expect(router.state.location.pathname).toBe('/library'))
    expect(router.state.location.search).toEqual({ q: 'budget', sort: 'type' })
  })
})
