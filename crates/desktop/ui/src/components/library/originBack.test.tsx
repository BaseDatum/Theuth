import '@/lib/panes.testing'
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider, useSearch } from '@tanstack/react-router'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { filterFromSearch, filterToSearch, INITIAL_FILTER_STATE, type LibraryFilterState } from './libraryFilter'
import { libraryOriginSearch, rememberLibraryReturn, resetLibraryReturn, validateLibrarySearch } from './origin'

/** Artifacts + PDF chips, a project chip with a space, free text, and a non-default sort. */
const FILTER: LibraryFilterState = {
  tokens: [
    { kind: 'type', value: 'artifact' },
    { kind: 'sub', value: 'pdf' },
    { kind: 'project', value: 'my app' },
  ],
  text: 'budget review',
  sort: 'name',
}

let unmount = async () => {}
afterEach(async () => {
  await unmount()
  resetLibraryReturn()
})

describe('Back from a page opened from the Library', () => {
  test('filter <-> /library search round-trips chips, query and sort; defaults stay empty', () => {
    expect(filterFromSearch(validateLibrarySearch(filterToSearch(FILTER)))).toEqual(FILTER)
    expect(filterToSearch(INITIAL_FILTER_STATE)).toEqual({})
    expect(filterFromSearch({})).toEqual(INITIAL_FILTER_STATE)
  })

  test('?type= selects that chip, composing with q and sort without duplicating a chip q already has', () => {
    const chip = { kind: 'type', value: 'artifact' } as const
    expect(filterFromSearch(validateLibrarySearch({ type: 'artifact' }))).toEqual({ ...INITIAL_FILTER_STATE, tokens: [chip] })
    expect(filterFromSearch(validateLibrarySearch({ type: 'artifacts' })).tokens).toEqual([chip])
    expect(filterFromSearch(validateLibrarySearch({ type: 'artifact', q: 'sub:pdf budget', sort: 'name' }))).toEqual({
      tokens: [chip, { kind: 'sub', value: 'pdf' }],
      text: 'budget',
      sort: 'name',
    })
    expect(filterFromSearch(validateLibrarySearch({ type: 'artifact', q: 'type:artifact budget' })).tokens).toEqual([chip])
    expect(filterFromSearch(validateLibrarySearch({ type: 'nonsense' }))).toEqual(INITIAL_FILTER_STATE)
  })

  test('clicking the Library band restores the previous chips and search on /library', async () => {
    rememberLibraryReturn(filterToSearch(FILTER))

    const root = createRootRoute({
      component: () => (
        <TooltipProvider>
          <SidebarProvider>
            <LibraryOriginBand />
            <Outlet />
          </SidebarProvider>
        </TooltipProvider>
      ),
    })
    const terminal = createRoute({
      getParentRoute: () => root,
      path: '/terminal/$engine/$shell',
      validateSearch: (s: Record<string, unknown>) => libraryOriginSearch(s),
      component: () => <p data-page="terminal">terminal</p>,
    })
    const library = createRoute({
      getParentRoute: () => root,
      path: '/library',
      validateSearch: validateLibrarySearch,
      component: function LibraryStub() {
        const search = useSearch({ from: '/library' })
        return <pre data-page="library">{JSON.stringify(filterFromSearch(search))}</pre>
      },
    })
    const router = createRouter({
      routeTree: root.addChildren([terminal, library]),
      history: createMemoryHistory({ initialEntries: ['/terminal/self/term-1?from=library'] }),
    })

    const host = document.body.appendChild(document.createElement('div'))
    const app = createRoot(host)
    unmount = async () => {
      await act(async () => app.unmount())
      host.remove()
    }
    await act(async () => {
      app.render(<RouterProvider router={router} />)
    })
    await waitForEl(() => host.querySelector('[data-page="terminal"]'))

    const back = host.querySelector<HTMLAnchorElement>('[data-library-back-band] a[href^="/library"]')
    expect(back, 'Library band link').not.toBeNull()
    await act(async () => back!.click())
    const page = await waitForEl(() => host.querySelector('[data-page="library"]'))

    expect(router.state.location.pathname).toBe('/library')
    expect(JSON.parse(page.textContent ?? '')).toEqual(FILTER)
    expect(host.querySelector('[data-library-back-band]')).toBeNull()
  })

  test('without the origin param no band renders', async () => {
    const root = createRootRoute({
      component: () => (
        <TooltipProvider>
          <SidebarProvider>
            <LibraryOriginBand />
            <Outlet />
          </SidebarProvider>
        </TooltipProvider>
      ),
    })
    const page = createRoute({ getParentRoute: () => root, path: '/terminal/$engine/$shell', component: () => <p data-page="terminal" /> })
    const router = createRouter({
      routeTree: root.addChildren([page]),
      history: createMemoryHistory({ initialEntries: ['/terminal/self/term-1'] }),
    })
    const host = document.body.appendChild(document.createElement('div'))
    const app = createRoot(host)
    unmount = async () => {
      await act(async () => app.unmount())
      host.remove()
    }
    await act(async () => {
      app.render(<RouterProvider router={router} />)
    })
    await waitForEl(() => host.querySelector('[data-page="terminal"]'))
    expect(host.querySelector('[data-library-back-band]')).toBeNull()
  })
})

async function waitForEl<T extends Element>(find: () => T | null): Promise<T> {
  return vi.waitFor(() => {
    const el = find()
    if (!el) throw new Error('not rendered yet')
    return el
  })
}
