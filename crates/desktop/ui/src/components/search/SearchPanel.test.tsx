import '../settings/test-dom'
if (typeof window.HTMLElement.prototype.scrollIntoView !== 'function') {
  window.HTMLElement.prototype.scrollIntoView = () => {}
}
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TileHost } from '@/components/tiles/host'
import { SearchTrigger } from '@/components/sidebar/SearchTrigger'
import { TooltipProvider } from '@/components/ui/tooltip'
import { applyLayoutOp, makeTileId, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { CATEGORIES, CHIP_DEBOUNCE_MS, activeCategories, openSearch, useSearchState } from '@/lib/search'
import { DEBOUNCE_MS } from '@/lib/search-queue'
import { availableViews, validateViewPath, viewTitle } from '@/lib/view-title'
import type { SearchCategory } from '@/rpc/bindings/method.rpc_2dcompose.input'
import type { SearchGroup, SearchResponse } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { SearchPanel, type SearchPanelProps, destinationHref } from './SearchPanel'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  search: vi.fn(),
  searchRefresh: vi.fn(async () => {}),
  listSessions: vi.fn(async () => []),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  useNavigate: () => mocks.navigate,
  useParams: () => ({}),
}))

vi.mock('@/components/chat/NewChatPane', () => ({
  machineRows: () => [],
  openNewChatOn: vi.fn(),
}))

vi.mock('@/rpc/capabilities', () => ({
  Capability: ({ children }: { children?: ReactNode }) => <>{children}</>,
  useQuerySupport: () => true,
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({
    search: mocks.search,
    search_refresh: mocks.searchRefresh,
    list_sessions: mocks.listSessions,
  }),
}))

vi.mock('@/components/tasks/queries', () => ({
  useMesh: () => ({ data: undefined }),
}))

vi.mock('@/lib/speech', () => ({
  useVoice: () => false,
}))

vi.mock('@/lib/dictation', () => ({
  useBox: (_api: unknown, text: string) => ({
    shown: text,
    dictating: false,
    dict: { phase: 'idle' },
    reason: null,
    toggle: () => {},
  }),
  tap: () => null,
  onLevels: () => () => {},
}))

vi.mock('@/hooks/use-mobile', () => ({
  useIsMobile: () => false,
  isMobileLayout: () => false,
}))

function noteGroup(id: string, title: string): SearchGroup {
  return {
    category: 'notes',
    page: {
      state: 'ready',
      coverage: 'complete',
      has_more: false,
      notices: [],
      hits: [
        {
          doc: { id, title, kind: 'note', updated_ms: BigInt(Date.now()), project: null },
          block: 'b1',
          heading: null,
          match: { field: 'title', snippet: title, ranges: [] },
        },
      ],
    },
  } as unknown as SearchGroup
}

function sessionGroup(id: string, title: string): SearchGroup {
  return {
    category: 'sessions',
    page: {
      state: 'ready',
      coverage: 'complete',
      has_more: false,
      notices: [],
      hits: [
        {
          session: id,
          seq: null,
          title,
          kind: 'title',
          role: 'user',
          snippet: title,
          ranges: [],
          matches: 1,
          updated_at: new Date().toISOString(),
          archived: false,
          context_removed: false,
        },
      ],
    },
  } as unknown as SearchGroup
}

function resetSearchStore() {
  useSearchState.getState().clearQuery()
  useSearchState.getState().setCategories([...CATEGORIES])
  useSearchState.getState().setDebouncedCategories([...CATEGORIES])
}

let unmount = async () => {}
let qc: QueryClient

async function mountPanel(props: Partial<SearchPanelProps> = {}, opts?: { hostLeaf?: string | null; client?: QueryClient }) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  qc =
    opts?.client ??
    new QueryClient({
      defaultOptions: { queries: { retry: false, staleTime: 30_000 } },
    })
  const node = (
    <QueryClientProvider client={qc}>
      <TileHost value={opts?.hostLeaf ?? null}>
        <SearchPanel mode="dialog" active {...props} />
      </TileHost>
    </QueryClientProvider>
  )
  await act(async () => {
    root.render(node)
  })
  unmount = async () => {
    await act(async () => {
      root.unmount()
    })
    host.remove()
  }
  return {
    host,
    rerender: async (next: Partial<SearchPanelProps>) => {
      await act(async () => {
        root.render(
          <QueryClientProvider client={qc}>
            <TileHost value={opts?.hostLeaf ?? null}>
              <SearchPanel mode="dialog" active {...next} />
            </TileHost>
          </QueryClientProvider>,
        )
      })
    },
  }
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set
  setter?.call(input, value)
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.clearAllMocks()
  resetSearchStore()
})

afterEach(async () => {
  await unmount()
  qc?.clear()
  untile()
  resetSearchStore()
  document.body.innerHTML = ''
  vi.useRealTimers()
})

describe('SearchPanel debounced chips, retained state, and pane integration', () => {
  test('rapid category chip toggles debounce into one search and keep previous results dimmed without flashing', async () => {
    let resolveSecond!: (r: SearchResponse) => void
    mocks.search
      .mockImplementationOnce(async () => ({
        groups: [sessionGroup('s1', 'Rust runtime'), noteGroup('n1', 'Rust notes')],
      }))
      .mockImplementationOnce(
        () =>
          new Promise<SearchResponse>((resolve) => {
            resolveSecond = resolve
          }),
      )

    await mountPanel({ mode: 'pane' })

    const input = document.querySelector<HTMLInputElement>('input[aria-label="Search query"]')!
    await act(async () => {
      setInputValue(input, 'rust')
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 10)
    })

    expect(mocks.search).toHaveBeenCalledTimes(1)
    expect(document.body.textContent).toContain('Rust runtime')
    expect(document.body.textContent).toContain('Rust notes')

    const chip = (label: string) =>
      document.querySelector<HTMLButtonElement>(`[data-search-chips] button[aria-label="${label}"]`)!

    // Chip order stays fixed and every chip keeps its indicator slot before and after toggling.
    const chipsBefore = [...document.querySelectorAll<HTMLButtonElement>('[data-search-chips] [data-slot="toggle-group-item"]')].map(
      (b) => b.getAttribute('aria-label'),
    )
    expect(chipsBefore).toHaveLength(CATEGORIES.length)

    // Rapidly deselect 3 chips within the 600ms debounce window.
    await act(async () => {
      chip('Artifacts').click()
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150)
    })
    await act(async () => {
      chip('Knowledge').click()
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150)
    })
    await act(async () => {
      chip('Meetings').click()
    })

    // Still zero new searches issued; previous results stay visible (dimmed), never flashing to Searching…
    expect(mocks.search).toHaveBeenCalledTimes(1)
    expect(document.body.textContent).toContain('Rust runtime')
    expect(document.body.textContent).not.toContain('Searching…')
    expect(document.querySelector('[cmdk-group]')?.className).toContain('opacity-50')

    // Chip order did not change and no chip was added/removed.
    const chipsAfter = [...document.querySelectorAll<HTMLButtonElement>('[data-search-chips] [data-slot="toggle-group-item"]')].map(
      (b) => b.getAttribute('aria-label'),
    )
    expect(chipsAfter).toEqual(chipsBefore)

    // Just before 600ms after the last click: still no second search.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(CHIP_DEBOUNCE_MS - 50)
    })
    expect(mocks.search).toHaveBeenCalledTimes(1)

    // Cross the 600ms threshold: exactly ONE new search fires with the final category set.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60)
    })
    expect(mocks.search).toHaveBeenCalledTimes(2)
    const secondCallCats = mocks.search.mock.calls[1]![1] as SearchCategory[]
    expect(secondCallCats).not.toContain('artifacts')
    expect(secondCallCats).not.toContain('knowledge')
    expect(secondCallCats).not.toContain('meetings')
    expect(secondCallCats).toContain('sessions')
    expect(secondCallCats).toContain('notes')

    // While the second search is still in flight, previous results remain visible dimmed (no flash to Searching…).
    expect(document.body.textContent).toContain('Rust runtime')
    expect(document.body.textContent).not.toContain('Searching…')

    // Once the debounced search resolves, updated results appear undimmed.
    await act(async () => {
      resolveSecond({ groups: [noteGroup('n2', 'Filtered rust note')] })
      await vi.advanceTimersByTimeAsync(0)
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(document.body.textContent).toContain('Filtered rust note')
    expect(document.querySelector('[cmdk-group]')?.className).not.toContain('opacity-50')
  })

  test('retains query, selected chips, results, selection and scroll across unmount and remount', async () => {
    mocks.search.mockImplementation(async () => ({
      groups: [noteGroup('n1', 'Quarterly plan')],
    }))

    await mountPanel({ mode: 'dialog' })

    const input = document.querySelector<HTMLInputElement>('input[aria-label="Search query"]')!
    await act(async () => {
      setInputValue(input, 'quarterly')
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 10)
    })
    expect(mocks.search).toHaveBeenCalledTimes(1)
    expect(document.body.textContent).toContain('Quarterly plan')

    // Deselect Sessions and wait for chip debounce to settle.
    await act(async () => {
      document.querySelector<HTMLButtonElement>('[data-search-chips] button[aria-label="Sessions"]')!.click()
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(CHIP_DEBOUNCE_MS + 10)
    })
    expect(mocks.search).toHaveBeenCalledTimes(2)

    // Record scroll position and active row in store.
    const list = document.querySelector<HTMLElement>('[cmdk-list]')!
    Object.defineProperty(list, 'scrollTop', { value: 144, writable: true, configurable: true })
    await act(async () => {
      list.dispatchEvent(new Event('scroll'))
      useSearchState.getState().setSelected('notes:n1:b1')
    })

    // Unmount completely, then remount with a brand-new QueryClient (simulating dialog close/reopen or pane remount).
    await unmount()
    await mountPanel({ mode: 'dialog' }, { client: new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 30_000 } } }) })

    const remountedInput = document.querySelector<HTMLInputElement>('input[aria-label="Search query"]')!
    expect(remountedInput.value).toBe('quarterly')
    expect(activeCategories(useSearchState.getState())).not.toContain('sessions')
    expect(document.body.textContent).toContain('Quarterly plan')
    expect(useSearchState.getState().selected).toBe('notes:n1:b1')
    const remountedList = document.querySelector<HTMLElement>('[cmdk-list]')!
    expect(remountedList.scrollTop).toBe(144)
    // Reopening from retained state reseeded the cache and did not trigger a redundant refetch.
    expect(mocks.search).toHaveBeenCalledTimes(2)

    // Clicking Clear resets query and results while preserving selected categories.
    await act(async () => {
      document.querySelector<HTMLButtonElement>('button[aria-label="Clear query"]')!.click()
    })
    expect(remountedInput.value).toBe('')
    expect(useSearchState.getState().groups).toEqual([])
    expect(activeCategories(useSearchState.getState())).not.toContain('sessions')
  })

  test('openSearch({ query }) and openSearch({ categories }) override retained state', async () => {
    mocks.search.mockImplementation(async (q: string) => ({
      groups: [noteGroup('n1', `Match for ${q}`)],
    }))

    await mountPanel({ mode: 'dialog' })
    await act(async () => {
      openSearch({ query: 'initial' })
      await vi.advanceTimersByTimeAsync(0)
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(document.querySelector<HTMLInputElement>('input[aria-label="Search query"]')!.value).toBe('initial')
    expect(mocks.search).toHaveBeenLastCalledWith('initial', expect.any(Array), 10)

    await act(async () => {
      openSearch({ categories: ['sessions'] })
      await vi.advanceTimersByTimeAsync(0)
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(activeCategories(useSearchState.getState())).toEqual(['sessions'])
    expect(mocks.search).toHaveBeenLastCalledWith('initial', ['sessions'], 10)

    await act(async () => {
      openSearch({ query: 'override-term' })
      await vi.advanceTimersByTimeAsync(0)
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(document.querySelector<HTMLInputElement>('input[aria-label="Search query"]')!.value).toBe('override-term')
    expect(activeCategories(useSearchState.getState())).toEqual([...CATEGORIES])
    expect(mocks.search).toHaveBeenLastCalledWith('override-term', [...CATEGORIES], 10)
  })

  test('clicking a result in a Search pane opens it in another pane while keeping the Search pane state', async () => {
    tiling(['chat-1'])
    const openedSearch = applyLayoutOp({ op: 'open_view', path: '/search' }, 'chat-1')
    expect(openedSearch.kind).toBe('done')
    const searchLeaf = tileLeaf(makeTileId('view', '', '/search'))

    mocks.search.mockImplementation(async () => ({
      groups: [noteGroup('note-42', 'Architecture Spec')],
    }))

    await mountPanel({ mode: 'pane' }, { hostLeaf: searchLeaf })
    await act(async () => {
      openSearch({ query: 'architecture' })
      await vi.advanceTimersByTimeAsync(0)
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(document.body.textContent).toContain('Architecture Spec')

    // Click the note result row inside the Search pane.
    const item = document.querySelector<HTMLElement>('[cmdk-item]')!
    await act(async () => {
      item.click()
    })

    // Note opened in its own view pane while the Search pane stayed in the layout with its state intact.
    const noteLeaf = tileLeaf(makeTileId('view', '', '/notes/note-42#b1'))
    expect(usePanes.getState().leaves).toContain(searchLeaf)
    expect(usePanes.getState().leaves).toContain(noteLeaf)
    expect(useSearchState.getState().query).toBe('architecture')
    expect(useSearchState.getState().groups).toHaveLength(1)
  })

  test('SearchTrigger drags /search into panes, still opens dialog on click, and /search is registered in view catalog', async () => {
    expect(validateViewPath('/search')).toEqual({ ok: true, normalized: '/search' })
    expect(viewTitle('/search')).toBe('Search')
    expect(availableViews().some((v) => v.path === '/search' && v.title === 'Search')).toBe(true)

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    await act(async () => {
      root.render(
        <TooltipProvider>
          <SearchTrigger />
        </TooltipProvider>,
      )
    })

    const btn = host.querySelector<HTMLButtonElement>('button[data-search-trigger]')!
    expect(btn).not.toBeNull()
    expect(btn.getAttribute('data-drag-row')).toBe('true')
    btn.setPointerCapture = vi.fn()
    btn.hasPointerCapture = vi.fn(() => false)
    btn.releasePointerCapture = vi.fn()

    // Plain click dispatches `theuth:search`.
    let opened = 0
    const onSearch = () => {
      opened++
    }
    window.addEventListener('theuth:search', onSearch)
    await act(async () => {
      btn.click()
    })
    expect(opened).toBe(1)

    // Dragging past slop starts a `{ kind: 'view', path: '/search', title: 'Search' }` pane drag.
    const PE = typeof window.PointerEvent === 'function' ? window.PointerEvent : (window.MouseEvent as typeof window.PointerEvent)
    await act(async () => {
      btn.dispatchEvent(new PE('pointerdown', { bubbles: true, button: 0, clientX: 10, clientY: 10 }))
      btn.dispatchEvent(new PE('pointermove', { bubbles: true, button: 0, clientX: 30, clientY: 10 }))
    })
    expect(usePanes.getState().drag?.payload).toEqual({ kind: 'view', path: '/search', title: 'Search' })

    // Cancel drag cleanly and clean up listener.
    await act(async () => {
      btn.dispatchEvent(new PE('pointercancel', { bubbles: true }))
    })
    expect(usePanes.getState().drag).toBeNull()
    window.removeEventListener('theuth:search', onSearch)

    await act(async () => {
      root.unmount()
    })
    host.remove()
  })

  test('renders Terminals chip, displays terminal search hits, and navigates to /terminals/$id#cmd-<seq>', async () => {
    expect(destinationHref({ category: 'terminals', id: '01JTERM1', commandSeq: 3 })).toBe('/terminals/01JTERM1#cmd-3')
    expect(destinationHref({ category: 'terminals', id: '01JTERM1', line: 42 })).toBe('/terminals/01JTERM1#L42')
    expect(destinationHref({ category: 'terminals', id: '01JTERM1' })).toBe('/terminals/01JTERM1')

    mocks.search.mockResolvedValue({
      groups: [
        {
          category: 'terminals',
          page: {
            state: 'ready',
            coverage: 'complete',
            has_more: false,
            notices: [],
            hits: [
              {
                id: '01JTERM1',
                href: 'theuth://terminals/01JTERM1#cmd-3',
                kind: 'agent_pty',
                engine: 'build-box',
                session_id: 'sess-1',
                name: 'cargo check',
                command: 'cargo check --workspace',
                cwd: '/repo',
                state: 'settled',
                exit: 'exited 0',
                started_ms: Date.now() - 60_000,
                ended_ms: Date.now() - 55_000,
                pinned: false,
                agent_visible: true,
                command_seq: 3,
                is_local_transcript: true,
                snippet: 'Finished dev profile',
                ranges: [{ start: 0, end: 8 }],
              },
            ],
          },
        },
      ],
    })

    useSearchState.getState().setCategories(['terminals'])
    useSearchState.getState().setDebouncedCategories(['terminals'])
    openSearch({ query: 'Finished' })

    const { host } = await mountPanel({ mode: 'dialog' })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10)
    })

    const terminalsChip = host.querySelector<HTMLButtonElement>('button[aria-label="Terminals"]')
    expect(terminalsChip).not.toBeNull()
    expect(host.textContent).toContain('cargo check')
    expect(host.textContent).toContain('build-box')
    expect(host.textContent).toContain('cmd #3')

    const item = host.querySelector<HTMLElement>('[cmdk-item]')!
    await act(async () => {
      item.click()
    })

    expect(mocks.navigate).toHaveBeenCalledWith({
      to: '/terminals/$id',
      params: { id: '01JTERM1' },
      hash: 'cmd-3',
    })
  })
})
