import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, useNavigate, useParams, useSearch } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { libraryOriginSearch, rememberLibraryReturn, resetLibraryReturn, validateLibrarySearch } from '@/components/library/origin'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'

vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
// `Document` reads its route through `getRouteApi('/knowledge/$')`; the test route has the same path.
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  getRouteApi: () => ({
    useParams: () => useParams({ strict: false }),
    useSearch: () => useSearch({ strict: false }),
    useNavigate: () => useNavigate(),
  }),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof import('@/lib/rpc')>()), useApi: () => ({ knowledge_get: () => new Promise(() => {}) }) }))
vi.mock('@/components/editor/useDocument', () => ({ useDocument: () => ({ provider: null, status: { kind: 'connecting' } }) }))
vi.mock('@/components/editor/DocumentPage', () => ({
  Frame: ({ children }: { children: unknown }) => h('article', null, children as never),
  Action: () => null,
  DocumentPage: () => null,
}))
vi.mock('@/components/knowledge/Editor', () => ({
  Editor: ({ onSaved }: { onSaved: (meta: unknown) => void }) => h('button', { 'data-act': 'save', onClick: () => onSaved({}) }, 'save'),
}))

import { Document } from './Document'

let unmount = async () => {}
afterEach(async () => {
  await unmount()
  resetLibraryReturn()
})

describe('saving a knowledge draft', () => {
  test('drops ?draft (the concept is written now) and keeps ?from=library, so the origin band and Back survive', async () => {
    rememberLibraryReturn({ q: 'type:knowledge plan', sort: 'type' })
    const root = createRootRoute({
      component: () =>
        h(QueryClientProvider, { client: new QueryClient() },
          h(TooltipProvider, null, h(SidebarProvider, null, h('div', null, h(LibraryOriginBand), h(Outlet))))),
    })
    const doc = createRoute({
      getParentRoute: () => root,
      path: '/knowledge/$',
      validateSearch: (s: Record<string, unknown>) => ({
        ...(typeof s.draft === 'string' ? { draft: s.draft } : {}),
        ...libraryOriginSearch(s),
      }),
      component: Document,
    })
    const library = createRoute({ getParentRoute: () => root, path: '/library', validateSearch: validateLibrarySearch, component: () => h('p') })
    const router = createRouter({ routeTree: root.addChildren([doc, library]), history: createMemoryHistory({ initialEntries: ['/knowledge/a/b?draft=New+idea&from=library'] }) })
    const host = document.body.appendChild(document.createElement('div'))
    const app = createRoot(host)
    unmount = async () => {
      await act(async () => app.unmount())
      host.remove()
    }
    await act(async () => app.render(h(RouterProvider, { router })))
    const save = await vi.waitFor(() => {
      const el = host.querySelector<HTMLElement>('[data-act="save"]')
      if (!el) throw new Error('editor not rendered yet')
      return el
    })
    await act(async () => save.click())
    await vi.waitFor(() => expect(router.state.location.search).toEqual({ from: 'library' }))
    expect(router.state.location.pathname).toBe('/knowledge/a/b')
    expect(host.querySelectorAll('[data-library-back-band]')).toHaveLength(1)

    await act(async () => host.querySelector<HTMLAnchorElement>('[data-library-back-band] a')!.click())
    await vi.waitFor(() => expect(router.state.location.pathname).toBe('/library'))
    expect(router.state.location.search).toEqual({ q: 'type:knowledge plan', sort: 'type' })
  })
})
