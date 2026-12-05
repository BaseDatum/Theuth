import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import {
  Outlet,
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  useParams,
  useSearch,
} from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { filterFromSearch, filterToSearch, type LibraryFilterState } from '@/components/library/libraryFilter'
import { rememberLibraryReturn, resetLibraryReturn, validateLibrarySearch } from '@/components/library/origin'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'

const env = vi.hoisted(() => ({ mobile: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => env.mobile, isMobileLayout: () => env.mobile }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), withCapability: (c: unknown) => c }))
// The page reads its route through `getRouteApi('/notebooks_/$id')`; the test route has the file-route's path but not its id.
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  getRouteApi: () => ({
    useParams: () => useParams({ strict: false }),
    useSearch: () => useSearch({ strict: false }),
  }),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('@/components/editor/useDocument', () => ({ useDocument: () => ({ provider: null, status: { kind: 'connecting' } }) }))
vi.mock('@/components/notes/useNotes', () => ({ useNotes: () => ({ data: [] }) }))
vi.mock('@/components/notebooks/useNotebook', () => ({
  useNotebook: () => ({ data: { doc: { id: 'nb1', title: 'DR failover' }, project: null, sources: 2 } }),
  useNotebookItems: () => ({ data: [{ kind: 'note', item: 'n1' }] }),
  useDescription: () => ({ data: '' }),
  firstLine: () => '',
}))
vi.mock('@/components/notebooks/ChatColumn', () => ({ ChatColumn: () => h('div', { 'data-col': 'chat' }) }))
vi.mock('@/components/sources/SourcesColumn', () => ({ SourcesColumn: () => h('div', { 'data-col': 'sources' }) }))
vi.mock('@/components/share/ShareDialog', () => ({ ShareAction: () => null }))
vi.mock('@/components/notebooks/NotesColumn', () => ({
  NotesColumn: ({ onOpen }: { onOpen?: (doc: string, fresh: boolean) => void }) =>
    h('button', { 'data-act': 'open-note', onClick: () => onOpen?.('n1', false) }, 'open note'),
}))
vi.mock('@/components/notebooks/NotePane', () => ({
  NotePane: ({ id, onBack }: { id: string; onBack: () => void }) => h('button', { 'data-act': 'close-note', 'data-note': id, onClick: onBack }, 'close note'),
}))
vi.mock('@/components/notebooks/NotebookHeaderActions', () => ({
  NotebookHeaderActions: ({ onAskChange }: { onAskChange: (ask: true | undefined) => void }) =>
    h('button', { 'data-act': 'ask', onClick: () => onAskChange(true) }, 'ask'),
}))
vi.mock('@/lib/notebooks-rpc', () => ({ useNotebooksApi: () => ({}), notebookKeys: { all: ['notebooks'] } }))

import { NotebookPage } from './NotebookPage'

/** Artifacts + PDF chips, free text, and a non-default sort. */
const FILTER: LibraryFilterState = {
  tokens: [
    { kind: 'type', value: 'notebook' },
    { kind: 'project', value: 'my app' },
  ],
  text: 'failover plan',
  sort: 'name',
}

let unmount = async () => {}
beforeEach(() => {
  env.mobile = false
  rememberLibraryReturn(filterToSearch(FILTER))
})
afterEach(async () => {
  await unmount()
  resetLibraryReturn()
})

async function open(entry: string) {
  const root = createRootRoute({
    component: () =>
      h(QueryClientProvider, { client: new QueryClient() },
        h(TooltipProvider, null, h(SidebarProvider, null, h(LibraryOriginBand), h(Outlet)))),
  })
  const notebook = createRoute({
    getParentRoute: () => root,
    path: '/notebooks/$id',
    // The real route's own validation (`routes/notebooks_.$id.tsx`): what survives a navigation is what it keeps.
    validateSearch: (s: Record<string, unknown>) => ({
      ...(s.from === 'library' ? { from: 'library' as const } : {}),
      ...(s.new === true ? { new: true as const } : {}),
      ...(s.tab === 'sources' || s.tab === 'chat' || s.tab === 'notes' ? { tab: s.tab } : {}),
      ...(s.ask === true || (typeof s.ask === 'string' && s.ask !== '') ? { ask: s.ask } : {}),
      ...(typeof s.note === 'string' && s.note !== '' ? { note: s.note } : {}),
    }),
    component: NotebookPage,
  })
  const library = createRoute({
    getParentRoute: () => root,
    path: '/library',
    validateSearch: validateLibrarySearch,
    component: function LibraryStub() {
      const search = useSearch({ from: '/library' })
      return h('pre', { 'data-page': 'library' }, JSON.stringify(filterFromSearch(search)))
    },
  })
  const router = createRouter({ routeTree: root.addChildren([notebook, library]), history: createMemoryHistory({ initialEntries: [entry] }) })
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

const click = (host: HTMLElement, selector: string) => act(async () => host.querySelector<HTMLElement>(selector)!.click())
const search = (router: { state: { location: { search: unknown } } }) => router.state.location.search as Record<string, unknown>

/** The Library band is still the shell's origin band, and Back from it restores the chips and search. */
const stillOrigin = (host: HTMLElement, router: { state: { location: { search: unknown } } }) => {
  expect(search(router).from).toBe('library')
  expect(host.querySelectorAll('[data-library-back-band]')).toHaveLength(1)
}
async function backRestores(host: HTMLElement, router: { state: { location: { pathname: string } } }) {
  await click(host, '[data-library-back-band] a[href^="/library"]')
  const page = await vi.waitFor(() => {
    const el = host.querySelector('[data-page="library"]')
    if (!el) throw new Error('not on the Library yet')
    return el
  })
  expect(router.state.location.pathname).toBe('/library')
  expect(JSON.parse(page.textContent ?? '')).toEqual(FILTER)
}

describe('a notebook opened from the Library keeps its origin band through in-page navigation', () => {
  test('columns layout: open a pane note, close it, open Ask', async () => {
    const { host, router } = await open('/notebooks/nb1?from=library')
    stillOrigin(host, router)

    await click(host, '[data-act="open-note"]')
    await vi.waitFor(() => expect(search(router).note).toBe('n1'))
    stillOrigin(host, router)

    await click(host, '[data-act="close-note"]')
    await vi.waitFor(() => expect(search(router).note).toBeUndefined())
    stillOrigin(host, router)

    await click(host, '[data-act="ask"]')
    await vi.waitFor(() => expect(search(router).ask).toBe(true))
    stillOrigin(host, router)

    await backRestores(host, router)
  })

  test('phone layout: switching tabs', async () => {
    env.mobile = true
    const { host, router } = await open('/notebooks/nb1?from=library')
    stillOrigin(host, router)

    await click(host, '[role="tab"]:nth-child(3)')
    await vi.waitFor(() => expect(search(router).tab).toBe('notes'))
    stillOrigin(host, router)

    await click(host, '[role="tab"]:nth-child(2)')
    await vi.waitFor(() => expect(search(router).tab).toBeUndefined())
    stillOrigin(host, router)

    await backRestores(host, router)
  })

  test('a just-created notebook (?new) drops only the flag', async () => {
    const { host, router } = await open('/notebooks/nb1?from=library&new=true')
    await vi.waitFor(() => expect(search(router).new).toBeUndefined())
    stillOrigin(host, router)
    await backRestores(host, router)
  })
})
