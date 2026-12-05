import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createContext, createElement as h, useContext } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { libraryOriginSearch, rememberLibraryReturn, resetLibraryReturn, validateLibrarySearch } from '@/components/library/origin'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'

const art = (call_id: string, version: number) => ({
  call_id, session: 's1', name: 'a.zip', title: 'Archive', version, created_at: 1, bytes: 1, kind: 'archive', mime: 'application/zip', path: '/x', source: null, origin: null, pages: null,
})
const rows = [art('c2', 2), art('c1', 1)]
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({
    get_artifact: async (id: string) => rows.find((r) => r.call_id === id),
    list_artifacts: async () => rows,
    list_sessions: async () => [],
  }),
}))
vi.mock('./ArchiveView', () => ({ ArchiveView: () => null }))
// Radix Select needs pointer events jsdom lacks: a list of plain buttons that report the chosen value.
const Pick = createContext<(v: string) => void>(() => {})
vi.mock('@/components/ui/select', () => ({
  Select: ({ onValueChange, children }: { onValueChange: (v: string) => void; children: unknown }) => h(Pick.Provider, { value: onValueChange }, children as never),
  SelectTrigger: () => null,
  SelectValue: () => null,
  SelectContent: ({ children }: { children: unknown }) => h('div', null, children as never),
  SelectItem: ({ value, children }: { value: string; children: unknown }) => {
    const pick = useContext(Pick)
    return h('button', { 'data-version': value, onClick: () => pick(value) }, children as never)
  },
}))

import { Viewer } from './Viewer'

let unmount = async () => {}
afterEach(async () => {
  await unmount()
  resetLibraryReturn()
})

describe('the Viewer version select', () => {
  test('moving to another version keeps ?from=library: the origin band stays and Back restores the filter', async () => {
    rememberLibraryReturn({ q: 'type:artifact budget', sort: 'name' })
    const root = createRootRoute({
      component: () =>
        h(QueryClientProvider, { client: new QueryClient() },
          h(TooltipProvider, null, h(SidebarProvider, null, h('div', null, h(LibraryOriginBand), h(Outlet))))),
    })
    const artifact = createRoute({
      getParentRoute: () => root,
      path: '/artifacts/$callId',
      validateSearch: (s: Record<string, unknown>) => libraryOriginSearch(s),
      component: Viewer,
    })
    const library = createRoute({ getParentRoute: () => root, path: '/library', validateSearch: validateLibrarySearch, component: () => h('p') })
    const router = createRouter({ routeTree: root.addChildren([artifact, library]), history: createMemoryHistory({ initialEntries: ['/artifacts/c2?from=library'] }) })
    const host = document.body.appendChild(document.createElement('div'))
    const app = createRoot(host)
    unmount = async () => {
      await act(async () => app.unmount())
      host.remove()
    }
    await act(async () => app.render(h(RouterProvider, { router })))
    const older = await vi.waitFor(() => {
      const el = host.querySelector<HTMLElement>('[data-version="c1"]')
      if (!el) throw new Error('version list not rendered yet')
      return el
    })
    await act(async () => older.click())
    await vi.waitFor(() => expect(router.state.location.pathname).toBe('/artifacts/c1'))
    expect(router.state.location.search).toEqual({ from: 'library' })
    expect(host.querySelectorAll('[data-library-back-band]')).toHaveLength(1)

    await act(async () => host.querySelector<HTMLAnchorElement>('[data-library-back-band] a')!.click())
    await vi.waitFor(() => expect(router.state.location.pathname).toBe('/library'))
    expect(router.state.location.search).toEqual({ q: 'type:artifact budget', sort: 'name' })
  })
})
