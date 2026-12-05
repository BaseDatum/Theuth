import '@/lib/panes.testing'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, useNavigate } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { libraryOriginSearch } from '@/components/library/origin'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { SectionBand } from './SectionBand'

vi.mock('@/components/library/Overview', () => ({ LibraryOverview: () => null }))

let unmount = async () => {}
afterEach(async () => {
  await unmount()
  vi.restoreAllMocks()
})

// `SectionBand` is mounted once and its origin flips under it (a page's own navigation adds or drops `?from=library`):
// every hook must run on every render, whichever band it ends up drawing.
test('one SectionBand instance goes from the origin state to the plain band and back with no hooks-order error', async () => {
  vi.spyOn(window, 'scrollTo').mockImplementation(() => {})
  const errors = vi.spyOn(console, 'error').mockImplementation(() => {})
  let flip: (from: boolean) => Promise<void> = async () => {}
  const root = createRootRoute({ component: () => h(TooltipProvider, null, h(SidebarProvider, null, h(Outlet))) })
  const page = createRoute({
    getParentRoute: () => root,
    path: '/notes/$id',
    validateSearch: (s: Record<string, unknown>) => libraryOriginSearch(s),
    component: function Page() {
      const navigate = useNavigate()
      flip = (from) => navigate({ to: '/notes/$id', params: { id: 'n1' }, search: from ? { from: 'library' } : {} })
      return h('div', null, h(SectionBand, { group: 'library' }), h('p', { 'data-page': true }))
    },
  })
  const router = createRouter({ routeTree: root.addChildren([page]), history: createMemoryHistory({ initialEntries: ['/notes/n1?from=library'] }) })
  const host = document.body.appendChild(document.createElement('div'))
  const app = createRoot(host)
  unmount = async () => {
    await act(async () => app.unmount())
    host.remove()
  }
  await act(async () => app.render(h(RouterProvider, { router })))
  await vi.waitFor(() => expect(host.querySelector('[data-page]')).not.toBeNull())
  // Origin on: the shell draws the band, the page draws none.
  expect(host.querySelector('[data-library-back-band]')).toBeNull()

  await act(async () => void (await flip(false)))
  await vi.waitFor(() => expect(host.querySelector('[data-library-back-band]')).not.toBeNull())
  await act(async () => void (await flip(true)))
  await vi.waitFor(() => expect(host.querySelector('[data-library-back-band]')).toBeNull())

  expect(errors).not.toHaveBeenCalled()
})
