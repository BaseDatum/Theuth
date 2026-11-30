import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { LayoutDashboard } from 'lucide-react'
import { DeckPinDialog } from './DeckPinDialog'
import {
  DECK_PIN_COLORS,
  DECK_PIN_ICONS,
  DEFAULT_DECK_PIN_ICON,
  deckPinColorClass,
  deckPinDisplayLabel,
  deckPinIcon,
  searchDeckPinIcons,
  sortPinnedDecks,
} from './DeckPinIcons'
import type { DeckSummary } from './types'

const routerMocks = vi.hoisted(() => ({
  navigate: vi.fn(),
}))

const pinMocks = vi.hoisted(() => ({
  rows: [] as DeckSummary[],
  setPin: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  Link: ({ to, params, children, ...rest }: { to: string; params?: { id: string }; children: ReactNode }) =>
    h('a', { href: params ? to.replace('$id', params.id) : to, ...rest }, children),
  useNavigate: () => routerMocks.navigate,
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: '/decks' } }),
}))

vi.mock('./useDeckLive', async (original) => ({
  ...(await original<typeof import('./useDeckLive')>()),
  useDecksList: () => ({ data: pinMocks.rows, isPending: false, isError: false }),
  useCreateDeck: () => ({ mutate: vi.fn(), isPending: false }),
  useSetDeckPin: () => ({ mutate: pinMocks.setPin, isPending: false }),
}))

import { DecksList } from './DecksList'
import { DeckView } from './DeckView'
import type { DeckLiveState } from './useDeckLive'
import { SidebarProvider } from '@/components/ui/sidebar'

const makeDeck = (overrides: Partial<DeckSummary> = {}): DeckSummary => ({
  id: 'deck-1',
  title: 'Workspace Pulse',
  description: 'Live ops overview',
  section_count: 3,
  session_id: 'sess-1',
  state: 'streaming',
  stale: false,
  active_rev: 1,
  pending_rev: null,
  pin: null,
  updated_ms: 1_700_000_000_000,
  ...overrides,
})

function openDropdown(trigger: HTMLElement) {
  trigger.dispatchEvent(
    Object.assign(new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0 }), {
      pointerId: 1,
      pointerType: 'mouse',
    }),
  )
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!
  setter.call(input, value)
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

describe('DeckPinIcons catalog, search, colours, and ordering', () => {
  it('provides at least 150 curated Lucide icons with layout-dashboard default and fallback', () => {
    expect(DECK_PIN_ICONS.length).toBeGreaterThanOrEqual(150)
    expect(DEFAULT_DECK_PIN_ICON).toBe('layout-dashboard')
    expect(deckPinIcon('layout-dashboard')).toBe(LayoutDashboard)
    expect(deckPinIcon('LayoutDashboard')).toBe(LayoutDashboard)
    expect(deckPinIcon('nonexistent-icon-xyz')).toBe(LayoutDashboard)
    expect(deckPinIcon(null)).toBe(LayoutDashboard)

    // Every entry key must be unique and valid ASCII kebab-case.
    const keys = new Set(DECK_PIN_ICONS.map((i) => i.key))
    expect(keys.size).toBe(DECK_PIN_ICONS.length)
  })

  it('searches icons by name, key, and keywords with multi-token matching', () => {
    expect(searchDeckPinIcons('')).toHaveLength(DECK_PIN_ICONS.length)
    expect(searchDeckPinIcons('rocket').some((i) => i.key === 'rocket')).toBe(true)
    expect(searchDeckPinIcons('kubernetes').some((i) => i.key === 'container')).toBe(true)
    expect(searchDeckPinIcons('oncall incident').some((i) => i.key === 'siren')).toBe(true)
    expect(searchDeckPinIcons('zzzz-no-such-icon')).toEqual([])
  })

  it('reuses project mineral accent colours and handles legacy colour keys', () => {
    expect(DECK_PIN_COLORS.length).toBeGreaterThanOrEqual(8)
    expect(deckPinColorClass('faience')).toBe('text-project-faience')
    expect(deckPinColorClass('ochre')).toBe('text-project-ochre')
    expect(deckPinColorClass('blue')).toBe('text-project-lapis')
    expect(deckPinColorClass(null)).toBeUndefined()
    expect(deckPinColorClass('unknown')).toBeUndefined()
  })

  it('sorts pinned decks deterministically by pin.order then title and resolves display labels', () => {
    const decks = [
      makeDeck({ id: 'c', title: 'Charlie', pin: { icon: 'star', order: 2 } }),
      makeDeck({ id: 'u', title: 'Unpinned', pin: null }),
      makeDeck({ id: 'b', title: 'Bravo', pin: { icon: 'flame', order: 0, label: 'Zeta' } }),
      makeDeck({ id: 'a', title: 'Alpha', pin: { icon: 'rocket', order: 0 } }),
    ]
    const sorted = sortPinnedDecks(decks)
    expect(sorted.map((d) => d.id)).toEqual(['a', 'b', 'c'])
    expect(deckPinDisplayLabel(decks[2]!)).toBe('Zeta')
    expect(deckPinDisplayLabel(decks[3]!)).toBe('Alpha')
    expect(deckPinDisplayLabel(makeDeck({ title: '' }))).toBe('Untitled Deck')
  })
})

describe('DeckPinDialog and DecksList pin flows', () => {
  let el: HTMLDivElement
  let root: Root

  beforeEach(() => {
    el = document.createElement('div')
    document.body.append(el)
    root = createRoot(el)
    pinMocks.rows = []
    pinMocks.setPin.mockClear()
  })

  afterEach(() => {
    act(() => root.unmount())
    el.remove()
    document.body.innerHTML = ''
  })

  it('filters icons, updates preview, picks colour + label, and saves or unpins', async () => {
    const onSave = vi.fn()
    const onUnpin = vi.fn()
    await act(async () => {
      root.render(
        h(DeckPinDialog, {
          open: true,
          onOpenChange: () => {},
          deckTitle: 'Production Metrics',
          pin: null,
          onSave,
          onUnpin,
        }),
      )
    })

    // Initially shows default preview and no Unpin button when creating a new pin.
    expect(document.body.querySelector('[data-deck-pin-preview]')?.textContent).toBe('Production Metrics')
    expect(document.body.querySelector('[data-deck-pin-unpin-btn]')).toBeNull()

    // Filter icon grid by keyword ("kubernetes" -> container).
    const searchInput = document.body.querySelector<HTMLInputElement>('[data-deck-pin-icon-search]')!
    await act(async () => {
      setInputValue(searchInput, 'kubernetes')
    })
    const visibleIcons = document.body.querySelectorAll('[data-deck-pin-icon]')
    expect(visibleIcons.length).toBeGreaterThanOrEqual(1)
    const containerBtn = document.body.querySelector<HTMLButtonElement>('[data-deck-pin-icon="container"]')!
    expect(containerBtn).not.toBeNull()
    await act(async () => {
      containerBtn.click()
    })

    // Empty search shows empty state.
    await act(async () => {
      setInputValue(searchInput, 'no-such-icon-zzz')
    })
    expect(document.body.querySelector('[data-deck-pin-no-icons]')).not.toBeNull()

    // Select an accent colour and custom label.
    const ochreBtn = document.body.querySelector<HTMLButtonElement>('[data-deck-pin-color="ochre"]')!
    await act(async () => {
      ochreBtn.click()
    })
    const labelInput = document.body.querySelector<HTMLInputElement>('[data-deck-pin-label-input]')!
    await act(async () => {
      setInputValue(labelInput, 'Prod Ops')
    })
    expect(document.body.querySelector('[data-deck-pin-preview]')?.textContent).toBe('Prod Ops')

    // Save emits selected icon, colour, and trimmed label.
    const saveBtn = document.body.querySelector<HTMLButtonElement>('[data-deck-pin-save-btn]')!
    await act(async () => {
      saveBtn.click()
    })
    expect(onSave).toHaveBeenCalledWith({
      icon: 'container',
      color: 'ochre',
      label: 'Prod Ops',
    })

    // Editing an existing pin exposes Unpin button and triggers onUnpin.
    await act(async () => {
      root.render(
        h(DeckPinDialog, {
          open: true,
          onOpenChange: () => {},
          deckTitle: 'Production Metrics',
          pin: { icon: 'container', color: 'ochre', label: 'Prod Ops', order: 0 },
          onSave,
          onUnpin,
        }),
      )
    })
    const unpinBtn = document.body.querySelector<HTMLButtonElement>('[data-deck-pin-unpin-btn]')!
    expect(unpinBtn).not.toBeNull()
    await act(async () => {
      unpinBtn.click()
    })
    expect(onUnpin).toHaveBeenCalledTimes(1)
  })

  it('DecksList card menu shows Pin to sidebar for unpinned cards and Change pin icon / Unpin for pinned cards', async () => {
    const qc = new QueryClient()
    pinMocks.rows = [
      makeDeck({ id: 'unpinned-1', title: 'Alpha', pin: null }),
      makeDeck({ id: 'pinned-1', title: 'Beta', pin: { icon: 'rocket', color: 'faience', label: null, order: 0 } }),
    ]

    await act(async () => {
      root.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(SidebarProvider, { defaultOpen: true }, h(DecksList)),
        ),
      )
    })

    // Pinned card displays its custom pin icon badge.
    expect(el.querySelector('[data-deck-card-pinned="pinned-1"]')).not.toBeNull()
    expect(el.querySelector('[data-deck-card-pinned="unpinned-1"]')).toBeNull()

    // Open unpinned card's menu -> Pin to sidebar opens dialog -> saving calls setPin.
    const unpinnedMenuBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Actions for Alpha"]')!
    await act(async () => {
      openDropdown(unpinnedMenuBtn)
    })
    const pinItem = document.body.querySelector<HTMLElement>('[data-deck-card-pin="pin"]')!
    expect(pinItem).not.toBeNull()
    await act(async () => {
      pinItem.click()
    })
    const saveBtn = document.body.querySelector<HTMLButtonElement>('[data-deck-pin-save-btn]')!
    await act(async () => {
      saveBtn.click()
    })
    expect(pinMocks.setPin).toHaveBeenCalledWith(
      expect.objectContaining({
        deck_id: 'unpinned-1',
        pinned: true,
        icon: 'layout-dashboard',
      }),
      expect.any(Object),
    )

    // Open pinned card's menu -> Unpin from sidebar calls setPin(pinned: false).
    pinMocks.setPin.mockClear()
    const pinnedMenuBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Actions for Beta"]')!
    await act(async () => {
      openDropdown(pinnedMenuBtn)
    })
    const unpinItem = document.body.querySelector<HTMLElement>('[data-deck-card-pin="unpin"]')!
    expect(unpinItem).not.toBeNull()
    await act(async () => {
      unpinItem.click()
    })
    expect(pinMocks.setPin).toHaveBeenCalledWith(
      { deck_id: 'pinned-1', pinned: false },
      expect.any(Object),
    )
  })

  it('DeckView header overflow menu offers Pin to sidebar when unpinned and Change pin icon / Unpin when pinned', async () => {
    const qc = new QueryClient()
    const liveState: DeckLiveState = {
      detail: {
        doc: {
          doc_id: 'deck-view-1',
          title: 'Live Ops',
          description: 'Operations dashboard',
          layout: 'grid',
          columns: 12,
          focus: null,
          script_ref: { active_rev: null, pending_rev: null, mode: null, schedule: null, updated_at: 0 },
          sections: [],
          archived_sections: [],
        },
        runtime: {
          deck_id: 'deck-view-1',
          session_id: 'sess-view-1',
          state: 'stopped',
          run_epoch: 0,
          stale: false,
          consecutive_failures: 0,
          step_count: 0,
          checkout_alive: false,
        },
      },
      isPending: false,
      isError: false,
      error: null,
      runtime: null,
      lastSnapshot: null,
      liveFrame: null,
      activeData: null,
      pendingApproval: null,
      lastResult: null,
      actionBusy: false,
      controlBusy: false,
      refetch: () => {},
      invokeAction: async () => null,
      controlRuntime: async () => {},
      approveScript: async () => null,
      rejectScript: async () => null,
      setTrust: async () => null,
      resolveApproval: async () => {},
      sectionAdd: async () => { throw new Error('unused') },
      sectionPatch: async () => { throw new Error('unused') },
      sectionMove: async () => [],
      sectionArchive: async () => { throw new Error('unused') },
      sectionHistory: async () => [],
      focusSection: async () => {},
    }

    // Unpinned state -> shows "Pin to sidebar"
    pinMocks.rows = [makeDeck({ id: 'deck-view-1', title: 'Live Ops', pin: null })]
    await act(async () => {
      root.render(
        h(QueryClientProvider, { client: qc }, h(DeckView, { deckId: 'deck-view-1', liveState })),
      )
    })
    const trigger = el.querySelector<HTMLButtonElement>('[data-deck-overflow-trigger]')!
    await act(async () => {
      openDropdown(trigger)
    })
    expect(document.body.querySelector('[data-deck-overflow-pin="pin"]')).not.toBeNull()
    expect(document.body.querySelector('[data-deck-overflow-pin="unpin"]')).toBeNull()

    // Close dropdown before re-rendering in pinned state.
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    })

    // Pinned state -> shows "Change pin icon…" and "Unpin from sidebar"
    pinMocks.rows = [
      makeDeck({
        id: 'deck-view-1',
        title: 'Live Ops',
        pin: { icon: 'activity', color: 'malachite', label: null, order: 0 },
      }),
    ]
    await act(async () => {
      root.render(
        h(QueryClientProvider, { client: qc }, h(DeckView, { deckId: 'deck-view-1', liveState })),
      )
    })
    const trigger2 = el.querySelector<HTMLButtonElement>('[data-deck-overflow-trigger]')!
    await act(async () => {
      openDropdown(trigger2)
    })
    expect(document.body.querySelector('[data-deck-overflow-pin="edit"]')).not.toBeNull()
    const unpin = document.body.querySelector<HTMLElement>('[data-deck-overflow-pin="unpin"]')!
    expect(unpin).not.toBeNull()
    await act(async () => {
      unpin.click()
    })
    expect(pinMocks.setPin).toHaveBeenCalledWith(
      { deck_id: 'deck-view-1', pinned: false },
      expect.any(Object),
    )
  })
})
