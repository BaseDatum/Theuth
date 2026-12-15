import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { DeckSummary } from '@/components/decks/types'
import { SidebarMenu, SidebarProvider, useSidebar } from '@/components/ui/sidebar'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { tileId } from '@/lib/tiles'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import { terminalPath, useUserTerminals } from '@/store/terminals'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  openPopout: vi.fn(async () => {}),
  canPopout: vi.fn(() => true),
  createNote: vi.fn(),
  createWhiteboard: vi.fn(),
  createDeckMutate: vi.fn(),
  engineShell: vi.fn(),
  terminalsList: vi.fn(async (): Promise<unknown[]> => []),
  notes: [] as DocSummary[],
  boards: [] as DocSummary[],
  decks: [] as DeckSummary[],
  mesh: undefined as unknown,
  pathname: '/c/chat-1',
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => mocks.navigate,
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: mocks.pathname } }),
}))

vi.mock('@/lib/popout', () => ({
  POPOUT: false,
  canPopout: mocks.canPopout,
  isPopout: () => false,
  openPopout: mocks.openPopout,
  routeWindow: (href: string) => ({ kind: 'page', path: href }),
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { error: vi.fn() }),
}))

vi.mock('@/rpc/discovery', async (original) => ({
  ...(await original<typeof import('@/rpc/discovery')>()),
  supports: () => true,
}))

vi.mock('@/rpc/capabilities', async (original) => ({
  ...(await original<typeof import('@/rpc/capabilities')>()),
  useQuerySupport: () => true,
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({ engine_shell: mocks.engineShell, terminals_list: mocks.terminalsList }),
}))

vi.mock('@/components/notes/create', () => ({
  createNote: mocks.createNote,
}))

vi.mock('@/components/notes/useNotes', () => ({
  useNotes: (enabled = true) => ({ data: enabled ? mocks.notes : undefined }),
}))

vi.mock('@/components/whiteboard/useWhiteboards', () => ({
  useWhiteboards: (_limit = 500, enabled = true) => ({ data: enabled ? mocks.boards : undefined }),
  useCreateWhiteboard: () => mocks.createWhiteboard,
}))

vi.mock('@/components/decks/useDeckLive', () => ({
  useDecksList: (_limit = 50, enabled = true) => ({ data: enabled ? mocks.decks : undefined }),
  useCreateDeck: () => ({ mutate: mocks.createDeckMutate, isPending: false }),
}))

vi.mock('@/components/tasks/queries', () => ({
  useMesh: () => ({ data: mocks.mesh }),
}))

import { LibraryPopoverBody, LibraryRail, LibraryRow, resolveOpenMode } from './LibraryPopover'

const makeDoc = (id: string, title: string, updated_ms: number): DocSummary =>
  ({ id, title, updated_ms }) as unknown as DocSummary

const makeDeck = (id: string, title: string, updated_ms: number): DeckSummary => ({
  id,
  title,
  description: '',
  section_count: 1,
  session_id: `sess-${id}`,
  state: 'stopped',
  stale: false,
  updated_ms,
})

let unmount = async () => {}
let qc: QueryClient

async function mountRow() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(SidebarProvider, { defaultOpen: true }, h(SidebarMenu, null, h(LibraryRow, { className: 'h-9' }))),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  return host
}

async function mountRail() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(SidebarProvider, { defaultOpen: false }, h(LibraryRail, { itemClass: 'rail-item', wrap: (t) => t })),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  return host
}

const openExpandedPopover = async (host: HTMLElement) => {
  const trigger = host.querySelector<HTMLButtonElement>('button[aria-label="Library"]')!
  await act(async () => {
    trigger.click()
  })
  return trigger
}

const setInput = async (input: HTMLInputElement, value: string) => {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!
  await act(async () => {
    setter.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
}

const ptr = (type: string, clientX: number, clientY: number) =>
  Object.assign(
    new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }),
    { pointerId: 1, pointerType: 'mouse' },
  )

describe('LibraryPopover', () => {
  beforeEach(() => {
    untile()
    useUserTerminals.getState().clear()
    vi.clearAllMocks()
    mocks.canPopout.mockReturnValue(true)
    mocks.pathname = '/c/chat-1'
    mocks.mesh = { self_id: 'self-1', self_name: 'mac-studio', peers: [] }
    const now = Date.now()
    mocks.notes = [
      makeDoc('note-1', 'Architecture Spec', now - 10_000),
      makeDoc('note-2', 'Weekly Journal', now - 50_000),
    ]
    mocks.boards = [
      makeDoc('board-1', 'System Diagram', now - 20_000),
    ]
    mocks.decks = [
      makeDeck('deck-1', 'Release Metrics', now - 30_000),
    ]
  })

  afterEach(async () => {
    await unmount()
    qc?.clear()
    untile()
    useUserTerminals.getState().clear()
    document.body.innerHTML = ''
  })

  test('resolveOpenMode maps modifiers to tab/replace/beside/window', () => {
    expect(resolveOpenMode({})).toBe('tab')
    expect(resolveOpenMode({ metaKey: true })).toBe('replace')
    expect(resolveOpenMode({ ctrlKey: true })).toBe('replace')
    expect(resolveOpenMode({ altKey: true })).toBe('beside')
    expect(resolveOpenMode({ shiftKey: true })).toBe('window')
  })

  test('renders New rows, up to 8 Recent rows across all 4 kinds, footer, hint line, tour anchors, and keeps overflow-y-auto off PopoverContent', async () => {
    const now = Date.now()
    mocks.notes = Array.from({ length: 5 }, (_, i) => makeDoc(`n-${i}`, `Note ${i}`, now - (i + 1) * 1000))
    mocks.boards = Array.from({ length: 3 }, (_, i) => makeDoc(`b-${i}`, `Board ${i}`, now - (i + 6) * 1000))
    mocks.decks = Array.from({ length: 3 }, (_, i) => makeDeck(`d-${i}`, `Deck ${i}`, now - (i + 9) * 1000))
    useUserTerminals.getState().add({ engine: 'self-1', shell: 'term-1', name: 'mac-studio terminal', node: 'mac-studio' })

    const host = await mountRow()
    expect(host.querySelector('[data-tour="nav-library"]')).not.toBeNull()
    await openExpandedPopover(host)

    const popoverContent = document.body.querySelector<HTMLElement>('[data-slot="popover-content"]')!
    expect(popoverContent).not.toBeNull()
    // Liquid Glass constraint: no overflow-y-auto on PopoverContent; inner list scrolls instead.
    expect(popoverContent.className).not.toContain('overflow-y-auto')
    expect(popoverContent.querySelector('[data-library-scroll]')?.className).toContain('overflow-y-auto')

    const search = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    expect(search).not.toBeNull()

    const newRows = [...document.body.querySelectorAll<HTMLElement>('[data-library-new]')].map((el) => el.textContent?.trim())
    expect(newRows).toEqual(['New note', 'New board', 'New deck', 'New terminal'])

    const recentRows = [...document.body.querySelectorAll<HTMLElement>('[data-library-recent]')]
    expect(recentRows).toHaveLength(8)
    expect(recentRows[0]!.getAttribute('data-library-recent')).toBe('terminal')

    const footer = document.body.querySelector<HTMLButtonElement>('[data-library-footer]')!
    expect(footer.textContent?.trim()).toBe('Open full Library')
    expect(footer.querySelector('.lucide-landmark')).not.toBeNull()
    expect(footer.querySelector('.lucide-folder-open')).toBeNull()
    expect(document.body.querySelector('[data-library-hint]')?.textContent?.trim()).toBe(
      '↵ tab · ⌘↵ replace · ⌥↵ pane · ⇧↵ window',
    )

    // Hover action buttons on rows: Columns2 ("Open in new pane") and AppWindow ("Open in new window").
    const firstRow = document.body.querySelector('[data-library-new="note"]')!.closest('li')!
    expect(firstRow.querySelector('button[aria-label="Open in new pane"] .lucide-columns-2')).not.toBeNull()
    expect(firstRow.querySelector('button[aria-label="Open in new window"] .lucide-app-window')).not.toBeNull()

    // Expanded trigger uses Landmark icon.
    const rowTrigger = host.querySelector<HTMLButtonElement>('button[aria-label="Library"]')!
    expect(rowTrigger.querySelector('.lucide-landmark')).not.toBeNull()
    expect(rowTrigger.querySelector('.lucide-library')).toBeNull()

    // Rail trigger keeps data-tour="nav-library" and uses Landmark icon.
    await unmount()
    const railHost = await mountRail()
    const railTrigger = railHost.querySelector('button[aria-label="Library"]')!
    expect(railTrigger.getAttribute('data-tour')).toBe('nav-library')
    expect(railTrigger.querySelector('.lucide-landmark')).not.toBeNull()
    expect(railTrigger.querySelector('.lucide-library')).toBeNull()
  })

  test("after a relaunch (empty local store) a live engine shell is a Recent terminal row, and an agent's PTY job is not", async () => {
    mocks.terminalsList.mockResolvedValue([
      { id: 'term-live', opener: { kind: 'owner' }, engine: 'self-1', command: '/bin/zsh -l', name: null },
      { id: 'j1', opener: { kind: 'agent', session: 's1' }, engine: 'self-1', command: 'make', name: null },
    ])
    const host = await mountRow()
    await openExpandedPopover(host)
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
    const terminals = [...document.body.querySelectorAll<HTMLElement>('[data-library-recent="terminal"]')]
    expect(terminals).toHaveLength(1)
    expect(terminals[0]!.textContent).toContain('/bin/zsh -l')
  })

  test('search input filters New and Recent rows by title and resets highlight', async () => {
    const host = await mountRow()
    await openExpandedPopover(host)

    const input = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    await setInput(input, 'diagram')

    expect(document.body.querySelectorAll('[data-library-new]')).toHaveLength(0)
    const recent = [...document.body.querySelectorAll<HTMLElement>('[data-library-recent]')]
    expect(recent).toHaveLength(1)
    expect(recent[0]!.textContent).toContain('System Diagram')
    expect(recent[0]!.getAttribute('data-highlighted')).toBe('true')

    await setInput(input, 'deck')
    expect([...document.body.querySelectorAll<HTMLElement>('[data-library-new]')].map((el) => el.getAttribute('data-library-new'))).toEqual(['deck'])
    expect(document.body.querySelectorAll('[data-library-recent]')).toHaveLength(0)
  })

  test('Enter, Cmd+Enter, Alt+Enter, and Shift+Enter open with tab/replace/beside placement or openPopout', async () => {
    const ws = tiling(['a'])
    usePanes.getState().select('a')
    const host = await mountRow()

    // 1) Enter on recent board (System Diagram) -> new tab in active pane ('tab')
    await openExpandedPopover(host)
    const input1 = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    await setInput(input1, 'System Diagram')
    await act(async () => {
      input1.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
    })
    const boardLeaf = tileLeaf(tileId('view', '', '/whiteboards/board-1'))
    expect(usePanes.getState().leaves).toEqual(['a', boardLeaf])
    expect(ws.view(boardLeaf)!.panelId).toBe(ws.view('a')!.panelId)

    // 2) Alt+Enter on recent deck (Release Metrics) -> new pane beside ('right')
    usePanes.getState().select('a')
    await openExpandedPopover(host)
    const input2 = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    await setInput(input2, 'Release Metrics')
    await act(async () => {
      input2.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', altKey: true, bubbles: true, cancelable: true }))
    })
    const deckLeaf = tileLeaf(tileId('view', '', '/decks/deck-1'))
    expect(ws.view(deckLeaf)!.panelId).not.toBe(ws.view('a')!.panelId)

    // 3) Cmd+Enter on recent note (Architecture Spec) -> replace current pane ('center')
    usePanes.getState().select(boardLeaf)
    await openExpandedPopover(host)
    const input3 = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    await setInput(input3, 'Architecture Spec')
    await act(async () => {
      input3.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true }))
    })
    const noteLeaf = tileLeaf(tileId('note', '', 'note-1'))
    expect(usePanes.getState().leaves).toContain(noteLeaf)
    expect(usePanes.getState().leaves).not.toContain(boardLeaf)

    // 4) Shift+Enter on recent note (Weekly Journal) -> openPopout
    await openExpandedPopover(host)
    const input4 = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    await setInput(input4, 'Weekly Journal')
    await act(async () => {
      input4.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true, cancelable: true }))
    })
    expect(mocks.openPopout).toHaveBeenCalledWith({ kind: 'note', doc: 'note-2' })

    // 5) Shift+Enter when !canPopout() falls back to beside instead of calling openPopout, and hides window hover icon
    mocks.canPopout.mockReturnValue(false)
    mocks.openPopout.mockClear()
    usePanes.getState().select('a')
    await openExpandedPopover(host)
    expect(document.body.querySelector('button[aria-label="Open in new window"]')).toBeNull()
    const input5 = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    await setInput(input5, 'Weekly Journal')
    await act(async () => {
      input5.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true, cancelable: true }))
    })
    expect(mocks.openPopout).not.toHaveBeenCalled()
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('note', '', 'note-2')))
  })

  test('ArrowDown/ArrowUp move highlight and right-click / ArrowRight open the 4-mode menu', async () => {
    const host = await mountRow()
    await openExpandedPopover(host)
    const input = document.body.querySelector<HTMLInputElement>('input[placeholder="Search library or create…"]')!
    const items = () => [...document.body.querySelectorAll<HTMLElement>('[data-library-item]')]

    expect(items()[0]!.getAttribute('data-highlighted')).toBe('true')
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }))
    })
    expect(items()[1]!.getAttribute('data-highlighted')).toBe('true')
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }))
    })
    expect(items()[0]!.getAttribute('data-highlighted')).toBe('true')

    // ArrowRight opens the 4-mode menu for the highlighted row.
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
    })
    const menu = document.body.querySelector('[data-library-row-menu]')!
    expect(menu).not.toBeNull()
    expect(menu.textContent).toContain('New pane beside')
    expect(menu.textContent).toContain('Replace this pane')
    expect(menu.textContent).toContain('Tab in this pane')
    expect(menu.textContent).toContain('New window')

    // Right-click on a recent row also opens the 4-mode menu.
    const recentBoard = document.body.querySelector<HTMLElement>('[data-library-item="board:board-1"]')!
    await act(async () => {
      recentBoard.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    expect(document.body.querySelector('[data-library-row-menu]')).not.toBeNull()
  })

  test('rows are draggable (New via useCreateDrag, Recent via useTileDrag/useViewDrag) and popover hides while dragging then closes on drop', async () => {
    const term = { engine: 'self-1', shell: 'term-9', name: 'mac-studio terminal', node: 'mac-studio' }
    useUserTerminals.getState().add(term)

    const host = await mountRow()
    await openExpandedPopover(host)

    const newNoteBtn = document.body.querySelector<HTMLButtonElement>('[data-library-new="note"]')!
    newNoteBtn.setPointerCapture = () => {}
    newNoteBtn.releasePointerCapture = () => {}
    newNoteBtn.hasPointerCapture = () => false

    await act(async () => {
      newNoteBtn.dispatchEvent(ptr('pointerdown', 10, 10))
      newNoteBtn.dispatchEvent(ptr('pointermove', 40, 10))
    })
    expect(usePanes.getState().drag).toMatchObject({ session: '', title: 'New note' })
    expect(usePanes.getState().drag?.payload).toBeUndefined()
    // Popover stays mounted but invisible/pointer-events-none while dragging.
    const contentWhileDrag = document.body.querySelector<HTMLElement>('[data-slot="popover-content"]')!
    expect(contentWhileDrag).not.toBeNull()
    expect(contentWhileDrag.className).toContain('pointer-events-none')
    expect(contentWhileDrag.className).toContain('invisible')

    await act(async () => {
      newNoteBtn.dispatchEvent(ptr('pointercancel', 40, 10))
    })
    expect(usePanes.getState().drag).toBeNull()
    // Closes once the drag finishes.
    expect(document.body.querySelector('[data-slot="popover-content"]')).toBeNull()

    // Reopen and verify recent note (tile drag) and recent terminal (view drag).
    await openExpandedPopover(host)
    const noteRow = document.body.querySelector<HTMLButtonElement>('[data-library-item="note:note-1"]')!
    noteRow.setPointerCapture = () => {}
    noteRow.releasePointerCapture = () => {}
    noteRow.hasPointerCapture = () => false
    await act(async () => {
      noteRow.dispatchEvent(ptr('pointerdown', 10, 10))
      noteRow.dispatchEvent(ptr('pointermove', 40, 10))
    })
    expect(usePanes.getState().drag?.payload).toEqual({
      kind: 'tile',
      tileKind: 'note',
      key: 'note-1',
      props: { doc: 'note-1', title: 'Architecture Spec' },
      title: 'Architecture Spec',
    })
    await act(async () => {
      noteRow.dispatchEvent(ptr('pointercancel', 40, 10))
    })

    await openExpandedPopover(host)
    const termRow = document.body.querySelector<HTMLButtonElement>(`[data-library-item="terminal:${term.engine}:${term.shell}"]`)!
    termRow.setPointerCapture = () => {}
    termRow.releasePointerCapture = () => {}
    termRow.hasPointerCapture = () => false
    await act(async () => {
      termRow.dispatchEvent(ptr('pointerdown', 10, 10))
      termRow.dispatchEvent(ptr('pointermove', 40, 10))
    })
    expect(usePanes.getState().drag?.payload).toEqual({
      kind: 'view',
      path: terminalPath(term),
      title: term.name,
    })
    await act(async () => {
      termRow.dispatchEvent(ptr('pointercancel', 40, 10))
    })
  })

  test('New items create resources and respect beside/window open modes; multi-node terminal picker lists mesh peers', async () => {
    const ws = tiling(['a'])
    usePanes.getState().select('a')
    mocks.mesh = {
      self_id: 'self-1',
      self_name: 'mac-studio',
      peers: [{ id: 'peer-1', name: 'build-box', reachable: true, path: 'lan', last_seen_ms: Date.now() }],
    }
    mocks.createNote.mockResolvedValueOnce(makeDoc('n-new', 'Fresh Note', Date.now()))
    mocks.createWhiteboard.mockResolvedValueOnce('wb-new')
    mocks.engineShell.mockResolvedValueOnce({ engine: 'peer-1', shell: 'term-peer' })

    const host = await mountRow()

    // New note via Shift+click -> openPopout
    await openExpandedPopover(host)
    const newNoteBtn = document.body.querySelector<HTMLButtonElement>('[data-library-new="note"]')!
    await act(async () => {
      newNoteBtn.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, shiftKey: true }))
    })
    expect(mocks.createNote).toHaveBeenCalledTimes(1)
    expect(mocks.openPopout).toHaveBeenCalledWith({ kind: 'note', doc: 'n-new', fresh: true })

    // New board via normal click -> new tab in active pane ('tab')
    await openExpandedPopover(host)
    const newBoardBtn = document.body.querySelector<HTMLButtonElement>('[data-library-new="board"]')!
    await act(async () => {
      newBoardBtn.click()
    })
    expect(mocks.createWhiteboard).toHaveBeenCalledTimes(1)
    const wbLeaf = tileLeaf(tileId('view', '', '/whiteboards/wb-new'))
    expect(usePanes.getState().leaves).toContain(wbLeaf)
    expect(ws.view(wbLeaf)!.panelId).toBe(ws.view('a')!.panelId)

    // Multi-node terminal picker -> choose peer-1 -> launches shell on peer-1
    await openExpandedPopover(host)
    const chooseNodeBtn = document.body.querySelector<HTMLButtonElement>('[data-library-terminal-nodes]')!
    expect(chooseNodeBtn).not.toBeNull()
    await act(async () => {
      chooseNodeBtn.click()
    })
    expect(document.body.querySelector('[data-library-node-picker]')).not.toBeNull()
    const peerBtn = document.body.querySelector<HTMLButtonElement>('[data-terminal-node="peer-1"]')!
    await act(async () => {
      peerBtn.click()
    })
    expect(mocks.engineShell).toHaveBeenCalledWith('peer-1', expect.any(String))
    expect(useUserTerminals.getState().terminals).toHaveLength(1)
    expect(useUserTerminals.getState().terminals[0]?.engine).toBe('peer-1')
  })

  test('LibraryRail hover-opens on mouse enter and closes after CLOSE_DELAY on mouse leave', async () => {
    vi.useFakeTimers()
    try {
      const host = await mountRail()
      const trigger = host.querySelector<HTMLButtonElement>('button[aria-label="Library"]')!
      await act(async () => {
        trigger.dispatchEvent(ptr('pointerover', 10, 10))
        trigger.dispatchEvent(ptr('pointerenter', 10, 10))
      })
      expect(document.body.querySelector('[data-library-popover]')).not.toBeNull()

      await act(async () => {
        trigger.dispatchEvent(ptr('pointerout', 10, 10))
        trigger.dispatchEvent(ptr('pointerleave', 10, 10))
      })
      // Still open before CLOSE_DELAY
      expect(document.body.querySelector('[data-library-popover]')).not.toBeNull()

      await act(async () => {
        vi.advanceTimersByTime(200)
      })
      expect(document.body.querySelector('[data-library-popover]')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  test('on phone (isMobile): the Library body hides SidebarRowActions, OpenModeMenu, and shortcut hint while keeping full-page routing, sheet close, and terminal node picker', async () => {
    const prevMatchMedia = window.matchMedia
    window.matchMedia = ((query: string) => ({
      matches: query.includes('max-width: 767px'),
      media: query,
      onchange: null,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
      dispatchEvent: () => false,
    })) as typeof window.matchMedia

    mocks.mesh = {
      self_id: 'self-1',
      self_name: 'mac-studio',
      peers: [{ id: 'peer-1', name: 'build-box', reachable: true, path: 'lan', last_seen_ms: Date.now() }],
    }

    let sidebar: ReturnType<typeof useSidebar> | null = null
    function Capture() {
      sidebar = useSidebar()
      return null
    }
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    try {
      await act(async () => {
        root.render(
          h(
            QueryClientProvider,
            { client: qc },
            h(
              SidebarProvider,
              { defaultOpen: true },
              h(Capture),
              h(LibraryPopoverBody, { open: true, libraryPath: '/library', onClose: () => {} }),
            ),
          ),
        )
      })
      expect(sidebar!.isMobile).toBe(true)
      await act(async () => sidebar!.setOpenMobile(true))

      // No SidebarRowActions in the body.
      expect(host.querySelector('[data-sidebar-row-action]')).toBeNull()
      // No pane/window action buttons or shortcut hint inside the popover.
      expect(document.body.querySelector('[data-library-action]')).toBeNull()
      expect(document.body.querySelector('[data-sidebar-row-action]')).toBeNull()
      expect(document.body.querySelector('[data-library-hint]')).toBeNull()
      // Multi-node terminal picker button stays available on phone.
      expect(document.body.querySelector('[data-library-terminal-nodes]')).not.toBeNull()

      // Right-click / ArrowRight does not mount OpenModeMenu on phone.
      const recentBoard = document.body.querySelector<HTMLElement>('[data-library-item="board:board-1"]')!
      await act(async () => {
        recentBoard.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
      })
      expect(document.body.querySelector('[data-library-row-menu]')).toBeNull()

      // Tapping a recent item routes full-page and closes the mobile sidebar sheet.
      await act(async () => {
        recentBoard.click()
      })
      expect(mocks.navigate).toHaveBeenCalledWith({ to: '/whiteboards/$id', params: { id: 'board-1' } })
      expect(sidebar!.openMobile).toBe(false)
    } finally {
      await act(async () => root.unmount())
      host.remove()
      window.matchMedia = prevMatchMedia
    }
  })
  describe('touch', () => {
    const stubMedia = (matches: (query: string) => boolean) => {
      const prev = window.matchMedia
      window.matchMedia = ((query: string) => ({
        matches: matches(query),
        media: query,
        onchange: null,
        addEventListener() {},
        removeEventListener() {},
        addListener() {},
        removeListener() {},
        dispatchEvent: () => false,
      })) as typeof window.matchMedia
      return () => {
        window.matchMedia = prev
      }
    }
    const phone = (q: string) => q.includes('max-width: 767px') || q.includes('pointer: coarse')
    const ipad = (q: string) => q.includes('pointer: coarse')

    async function mountWithSidebar(node: ReturnType<typeof h>) {
      let sidebar: ReturnType<typeof useSidebar> | null = null
      function Capture() {
        sidebar = useSidebar()
        return null
      }
      const host = document.body.appendChild(document.createElement('div'))
      const root = createRoot(host)
      qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
      await act(async () => {
        root.render(h(QueryClientProvider, { client: qc }, h(SidebarProvider, { defaultOpen: true }, h(Capture), node)))
      })
      unmount = async () => {
        await act(async () => root.unmount())
        host.remove()
      }
      return { host, sidebar: () => sidebar! }
    }

    test('phone: tapping Library closes the sidebar sheet and opens /library, with no popover and nothing focused', async () => {
      const restore = stubMedia(phone)
      try {
        const { host, sidebar } = await mountWithSidebar(h(SidebarMenu, null, h(LibraryRow, { className: 'h-9' })))
        expect(sidebar().isMobile).toBe(true)
        await act(async () => sidebar().setOpenMobile(true))
        expect(sidebar().openMobile).toBe(true)

        const trigger = host.querySelector<HTMLButtonElement>('button[aria-label="Library"]')!
        expect(trigger.querySelector('.lucide-landmark')).not.toBeNull()
        expect(host.querySelector('[data-tour="nav-library"]')).not.toBeNull()
        await act(async () => {
          trigger.click()
        })

        expect(sidebar().openMobile).toBe(false)
        expect(mocks.navigate).toHaveBeenCalledWith({ to: '/library' })
        expect(document.body.querySelector('[data-slot="popover-content"]')).toBeNull()
        expect(document.body.querySelector('[data-library-popover]')).toBeNull()
        expect(document.activeElement?.tagName).not.toBe('INPUT')
      } finally {
        restore()
      }
    })

    test('iPad (>= 768 wide, coarse pointer): the desktop popover opens and does not focus the search field (no keyboard)', async () => {
      const restore = stubMedia(ipad)
      try {
        const { host, sidebar } = await mountWithSidebar(h(SidebarMenu, null, h(LibraryRow, { className: 'h-9' })))
        expect(sidebar().isMobile).toBe(false)
        await openExpandedPopover(host)
        const search = document.body.querySelector<HTMLInputElement>('input[aria-label="Search library or create"]')!
        expect(search).not.toBeNull()
        expect(document.activeElement).not.toBe(search)
      } finally {
        restore()
      }
    })

    test('iPad rail: the click-pinned Library popover does not focus the search field either', async () => {
      const restore = stubMedia(ipad)
      try {
        const host = await mountRail()
        await act(async () => {
          host.querySelector<HTMLButtonElement>('button[aria-label="Library"]')!.click()
        })
        const search = document.body.querySelector<HTMLInputElement>('input[aria-label="Search library or create"]')!
        expect(search).not.toBeNull()
        expect(document.activeElement).not.toBe(search)
      } finally {
        restore()
      }
    })

    test('desktop (fine pointer): a click opens the popover, focuses the search field, and does not navigate', async () => {
      const { host } = await mountWithSidebar(h(SidebarMenu, null, h(LibraryRow, { className: 'h-9' })))
      await openExpandedPopover(host)
      expect(document.body.querySelector('[data-slot="popover-content"] [data-library-popover]')).not.toBeNull()
      expect(mocks.navigate).not.toHaveBeenCalled()
      expect(document.activeElement).toBe(
        document.body.querySelector('input[aria-label="Search library or create"]'),
      )
    })
  })
})
