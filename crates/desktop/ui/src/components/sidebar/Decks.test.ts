import '../settings/test-dom'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { renderToString } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { DeckSummary } from '@/components/decks/types'
import { POPOVER_CAP } from './Rail'

const decksMock = vi.hoisted(() => ({
  rows: [] as DeckSummary[],
  mutate: vi.fn(),
  setPin: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  Link: ({ to, params, children, onClick, ...rest }: { to: string; params?: { id: string }; children: ReactNode; onClick?: (e: unknown) => void }) =>
    h('a', { href: params ? to.replace('$id', params.id) : to, onClick, ...rest }, children),
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: '/decks' } }),
}))

vi.mock('@/components/decks/useDeckLive', () => ({
  decksKey: ['decks'] as const,
  useDecksList: () => ({ data: decksMock.rows, isPending: false, isError: false }),
  useCreateDeck: () => ({ mutate: decksMock.mutate, isPending: false }),
  useSetDeckPin: () => ({ mutate: decksMock.setPin, isPending: false }),
}))

import {
  computePinMoveUpdates,
  deckIdFromPath,
  DecksMenu,
  DecksRail,
  PinnedDecksRail,
  PinnedDecksRows,
} from './Decks'

const deck = (i: number): DeckSummary => ({
  id: `deck-${i}`,
  title: `Deck ${i}`,
  description: `Description ${i}`,
  section_count: 3,
  session_id: `sess-${i}`,
  state: i === 0 ? 'streaming' : 'stopped',
  stale: false,
  active_rev: 1,
  pending_rev: null,
  updated_ms: 1_700_000_000_000 - i * 1000,
})

describe('Decks sidebar rail & popover', () => {
  let el: HTMLDivElement
  let root: Root

  beforeEach(() => {
    el = document.createElement('div')
    document.body.append(el)
    root = createRoot(el)
    decksMock.rows = []
    decksMock.mutate.mockClear()
    decksMock.setPin.mockClear()
  })

  afterEach(() => {
    act(() => root.unmount())
    el.remove()
    document.body.innerHTML = ''
  })

  it('renders EXACTLY ONE collapsed rail button regardless of how many Decks exist', async () => {
    for (const count of [0, 1, 5, POPOVER_CAP + 12]) {
      decksMock.rows = Array.from({ length: count }, (_, i) => deck(i))
      await act(async () => {
        root.render(h(DecksRail, { itemClass: 'rail-item', wrap: (t) => t }))
      })
      const buttons = el.querySelectorAll('[data-decks-rail-button]')
      expect(buttons).toHaveLength(1)
      expect(buttons[0]!.getAttribute('aria-label')).toBe('Decks')
      // Never renders per-deck buttons directly in the collapsed rail.
      expect(el.querySelectorAll('[data-deck]')).toHaveLength(0)
    }
  })

  it('popover lists recent decks capped at POPOVER_CAP plus New deck, Workspace Pulse (Example), and All decks', () => {
    const rows = Array.from({ length: POPOVER_CAP + 4 }, (_, i) => deck(i))
    const html = renderToString(
      h(DecksMenu, {
        rows,
        active: 'deck-0',
        onNew: () => {},
        onNewExample: () => {},
        onPick: () => {},
      }),
    )
    expect(html.match(/data-deck="/g)).toHaveLength(POPOVER_CAP)
    expect(html).toContain('href="/decks/deck-0"')
    expect(html).not.toContain(`/decks/deck-${POPOVER_CAP}"`)
    expect(html).toContain('New deck')
    expect(html).toContain('Workspace Pulse (Example)')
    expect(html).toContain('href="/decks"')
    expect(html.replace(/<!-- -->/g, '')).toContain(`All decks (${POPOVER_CAP + 4})`)
  })

  it('empty list still offers New deck, Workspace Pulse (Example), and All decks', () => {
    const html = renderToString(
      h(DecksMenu, {
        rows: [],
        onNew: () => {},
        onNewExample: () => {},
        onPick: () => {},
      }),
    )
    expect(html).toContain('New deck')
    expect(html).toContain('Workspace Pulse (Example)')
    expect(html).not.toContain('data-deck="')
    expect(html).toContain('All decks')
  })

  it('decodes /decks/<id> paths safely and does not throw on malformed % sequences (L2)', () => {
    expect(deckIdFromPath('/chat')).toBeUndefined()
    expect(deckIdFromPath('/decks')).toBe('')
    expect(deckIdFromPath('/decks/deck%20pulse')).toBe('deck pulse')
    expect(() => deckIdFromPath('/decks/%E0%A4%A')).not.toThrow()
    expect(deckIdFromPath('/decks/%E0%A4%A')).toBe('%E0%A4%A')
  })

  it('omits empty <ul>, shows loading/error states, handles invalid timestamps, and wraps ArrowDown/ArrowUp/Home/End focus (Medium #10)', async () => {
    // Empty list omits <ul> and displays loading/error states when applicable
    const emptyHtml = renderToString(
      h(DecksMenu, { rows: [], isPending: true, onNew: () => {}, onPick: () => {} }),
    )
    expect(emptyHtml).not.toContain('<ul')
    expect(emptyHtml).toContain('data-decks-loading')

    const errHtml = renderToString(
      h(DecksMenu, { rows: [], isError: true, errorMessage: 'RPC offline', onNew: () => {}, onPick: () => {} }),
    )
    expect(errHtml).not.toContain('<ul')
    expect(errHtml).toContain('RPC offline')

    // Invalid updated_ms does not throw RangeError
    const badTsRow: DeckSummary = { ...deck(0), updated_ms: Number.NaN }
    expect(() =>
      renderToString(h(DecksMenu, { rows: [badTsRow], onNew: () => {}, onPick: () => {} })),
    ).not.toThrow()

    // Mounted keyboard navigation across [data-rail-item] rows
    await act(async () => {
      root.render(
        h(DecksMenu, {
          rows: [deck(0), deck(1)],
          onNew: () => {},
          onNewExample: () => {},
          onPick: () => {},
        }),
      )
    })
    const menu = el.querySelector<HTMLElement>('[data-decks-menu]')!
    const items = [...menu.querySelectorAll<HTMLElement>('[data-rail-item]')]
    expect(items.length).toBe(5) // New, Example, deck-0, deck-1, All decks

    items[0]!.focus()
    expect(document.activeElement).toBe(items[0])

    await act(async () => {
      items[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }))
    })
    expect(document.activeElement).toBe(items[1])

    await act(async () => {
      items[1]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true, cancelable: true }))
    })
    expect(document.activeElement).toBe(items[items.length - 1])

    // ArrowDown from last wraps to first
    await act(async () => {
      items[items.length - 1]!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }),
      )
    })
    expect(document.activeElement).toBe(items[0])

    // ArrowUp from first wraps to last
    await act(async () => {
      items[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }))
    })
    expect(document.activeElement).toBe(items[items.length - 1])

    await act(async () => {
      items[items.length - 1]!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }),
      )
    })
    expect(document.activeElement).toBe(items[0])
  })

  it('attaches /decks drag payloads to DecksRail and DecksRow, guards popover while dragging, and preserves DecksMenu/DecksList drag payloads', async () => {
    const { QueryClient, QueryClientProvider } = await import('@tanstack/react-query')
    const { DecksRow } = await import('./Decks')
    const { DecksList } = await import('@/components/decks/DecksList')
    const { SidebarProvider } = await import('@/components/ui/sidebar')
    const { usePanes } = await import('@/lib/panes')
    decksMock.rows = [deck(0)]

    const pointerEv = (type: string, clientX: number, clientY: number) =>
      Object.assign(
        new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }),
        { pointerId: 1, pointerType: 'mouse' },
      )

    const startDragFrom = async (target: HTMLElement) => {
      usePanes.setState({ drag: null })
      target.setPointerCapture = () => {}
      target.releasePointerCapture = () => {}
      target.hasPointerCapture = () => false
      await act(async () => {
        target.dispatchEvent(pointerEv('pointerdown', 10, 10))
      })
      await act(async () => {
        target.dispatchEvent(pointerEv('pointermove', 30, 10))
      })
      const payload = usePanes.getState().drag?.payload
      await act(async () => {
        target.dispatchEvent(pointerEv('pointerup', 30, 10))
      })
      usePanes.setState({ drag: null })
      return payload
    }

    // 1) Collapsed DecksRail: click opens popover; drag carries /decks payload and suppresses popover
    await act(async () => {
      root.render(h(DecksRail, { itemClass: 'rail-item', wrap: (t) => t }))
    })
    const railBtn = el.querySelector<HTMLButtonElement>('[data-decks-rail-button]')!
    expect(railBtn.getAttribute('data-drag-row')).toBe('true')
    await act(async () => {
      railBtn.click()
    })
    expect(document.body.querySelector('[data-decks-menu]')).not.toBeNull()
    // Close popover before testing drag.
    await act(async () => {
      railBtn.click()
    })
    expect(document.body.querySelector('[data-decks-menu]')).toBeNull()
    expect(await startDragFrom(railBtn)).toEqual({ kind: 'view', path: '/decks', title: 'Decks' })
    // Trailing click immediately after drag is swallowed by usePressDrag so popover stays closed.
    await act(async () => {
      railBtn.click()
    })
    expect(document.body.querySelector('[data-decks-menu]')).toBeNull()

    // 2) Expanded DecksRow: click opens popover; drag carries /decks payload and suppresses popover
    await act(async () => {
      root.render(h(SidebarProvider, { defaultOpen: true }, h(DecksRow)))
    })
    const rowBtn = el.querySelector<HTMLButtonElement>('[data-decks-row-button]')!
    expect(rowBtn.getAttribute('data-drag-row')).toBe('true')
    await act(async () => {
      rowBtn.click()
    })
    expect(document.body.querySelector('[data-decks-menu]')).not.toBeNull()
    await act(async () => {
      rowBtn.click()
    })
    expect(document.body.querySelector('[data-decks-menu]')).toBeNull()
    expect(await startDragFrom(rowBtn)).toEqual({ kind: 'view', path: '/decks', title: 'Decks' })
    await act(async () => {
      rowBtn.click()
    })
    expect(document.body.querySelector('[data-decks-menu]')).toBeNull()

    // 3) DecksMenu item and DecksList row carry per-deck /decks/<id> drag payload
    await act(async () => {
      root.render(h(DecksMenu, { rows: [deck(0)], onNew: () => {}, onPick: () => {} }))
    })
    const menuDeck = el.querySelector<HTMLElement>('[data-deck="deck-0"]')!
    expect(await startDragFrom(menuDeck)).toEqual({ kind: 'view', path: '/decks/deck-0', title: 'Deck 0' })

    const qc = new QueryClient()
    await act(async () => {
      root.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(SidebarProvider, { defaultOpen: true }, h(DecksList)),
        ),
      )
    })
    const listRow = el.querySelector<HTMLElement>('[data-deck-row="deck-0"]')!
    expect(await startDragFrom(listRow)).toEqual({ kind: 'view', path: '/decks/deck-0', title: 'Deck 0' })
  })

  it('renders pinned decks in order under Decks in both expanded sidebar and collapsed rail, updates live on rename/delete, shows live/error dots, and supports drag into panes', async () => {
    const { SidebarProvider } = await import('@/components/ui/sidebar')
    const { usePanes } = await import('@/lib/panes')
    const pinnedA: DeckSummary = {
      ...deck(0),
      id: 'ops',
      title: 'Ops Pulse',
      state: 'streaming',
      pin: { icon: 'flame', color: 'ochre', label: null, order: 2 },
    }
    const pinnedB: DeckSummary = {
      ...deck(1),
      id: 'alerts',
      title: 'Alert Radar',
      state: 'error',
      pin: { icon: 'siren', color: 'carnelian', label: 'Incidents', order: 0 },
    }
    const unpinned: DeckSummary = {
      ...deck(2),
      id: 'draft',
      title: 'Draft Deck',
      state: 'stopped',
      pin: null,
    }
    decksMock.rows = [pinnedA, pinnedB, unpinned]

    // Expanded sidebar: ordered by pin.order (alerts first, then ops), unpinned excluded.
    await act(async () => {
      root.render(h(SidebarProvider, { defaultOpen: true }, h(PinnedDecksRows, { className: 'h-9' })))
    })
    const rows = [...el.querySelectorAll<HTMLElement>('[data-pinned-deck-row]')]
    expect(rows.map((r) => r.getAttribute('data-pinned-deck-row'))).toEqual(['alerts', 'ops'])
    expect(rows[0]!.textContent).toContain('Incidents')
    expect(rows[1]!.textContent).toContain('Ops Pulse')
    expect(rows[0]!.querySelector('[data-pinned-deck-dot="error"]')).not.toBeNull()
    expect(rows[1]!.querySelector('[data-pinned-deck-dot="live"]')).not.toBeNull()
    expect(rows[0]!.querySelector('svg')?.getAttribute('class')).toContain('text-project-carnelian')
    expect(rows[1]!.querySelector('svg')?.getAttribute('class')).toContain('text-project-ochre')

    // Drag from expanded pinned row starts a view drag for /decks/<id>.
    const link = el.querySelector<HTMLElement>('[data-pinned-deck="ops"]')!
    link.setPointerCapture = () => {}
    link.releasePointerCapture = () => {}
    link.hasPointerCapture = () => false
    const ptr = (type: string, clientX: number, clientY: number) =>
      Object.assign(
        new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }),
        { pointerId: 1, pointerType: 'mouse' },
      )
    await act(async () => {
      link.dispatchEvent(ptr('pointerdown', 10, 10))
    })
    await act(async () => {
      link.dispatchEvent(ptr('pointermove', 40, 10))
    })
    expect(usePanes.getState().drag?.payload).toEqual({
      kind: 'view',
      path: '/decks/ops',
      title: 'Ops Pulse',
    })
    await act(async () => {
      link.dispatchEvent(ptr('pointercancel', 40, 10))
    })

    // Live rename + delete: renamed deck updates label, deleted deck disappears.
    decksMock.rows = [{ ...pinnedA, title: 'Ops V2' }]
    await act(async () => {
      root.render(h(SidebarProvider, { defaultOpen: true }, h(PinnedDecksRows, { className: 'h-9' })))
    })
    const updatedRows = [...el.querySelectorAll<HTMLElement>('[data-pinned-deck-row]')]
    expect(updatedRows.map((r) => r.getAttribute('data-pinned-deck-row'))).toEqual(['ops'])
    expect(updatedRows[0]!.textContent).toContain('Ops V2')

    // Collapsed rail: renders icon buttons with tooltips, live/error dots, and drag payloads.
    decksMock.rows = [pinnedA, pinnedB]
    const tipLabels: string[] = []
    await act(async () => {
      root.render(
        h(PinnedDecksRail, {
          itemClass: 'rail-item',
          wrap: (label, trigger) => {
            tipLabels.push(label)
            return h('span', { 'data-rail-tip': label }, trigger)
          },
        }),
      )
    })
    const railItems = [...el.querySelectorAll<HTMLElement>('[data-pinned-deck-rail]')]
    expect(railItems.map((r) => r.getAttribute('data-pinned-deck-rail'))).toEqual(['alerts', 'ops'])
    expect(tipLabels).toEqual(['Incidents', 'Ops Pulse'])
    expect(railItems[0]!.querySelector('[data-pinned-deck-dot="error"]')).not.toBeNull()
    expect(railItems[1]!.querySelector('[data-pinned-deck-dot="live"]')).not.toBeNull()
    expect(railItems[0]!.getAttribute('href')).toBe('/decks/alerts')
    expect(railItems[1]!.getAttribute('data-drag-row')).toBe('true')
  })

  it('supports pinned row context menu actions (Rename label inline, Move up/down, Change icon, Unpin) and popover row Pin to sidebar', async () => {
    const { SidebarProvider } = await import('@/components/ui/sidebar')
    const pinnedFirst: DeckSummary = {
      ...deck(0),
      id: 'd1',
      title: 'Alpha Deck',
      pin: { icon: 'rocket', color: 'lapis', label: null, order: 0 },
    }
    const pinnedSecond: DeckSummary = {
      ...deck(1),
      id: 'd2',
      title: 'Beta Deck',
      pin: { icon: 'flame', color: null, label: 'Beta Short', order: 1 },
    }
    decksMock.rows = [pinnedFirst, pinnedSecond]

    // Pure reorder helper verifies move up/down updates.
    expect(computePinMoveUpdates([pinnedFirst, pinnedSecond], 0, -1)).toEqual([])
    expect(computePinMoveUpdates([pinnedFirst, pinnedSecond], 1, 1)).toEqual([])
    expect(computePinMoveUpdates([pinnedFirst, pinnedSecond], 1, -1)).toEqual([
      { deck_id: 'd2', order: 0 },
      { deck_id: 'd1', order: 1 },
    ])

    await act(async () => {
      root.render(h(SidebarProvider, { defaultOpen: true }, h(PinnedDecksRows, { className: 'h-9' })))
    })

    // Open context menu on second pinned row via right-click -> Move up.
    const row2Link = el.querySelector<HTMLElement>('[data-pinned-deck="d2"]')!
    await act(async () => {
      row2Link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    const moveUp = document.body.querySelector<HTMLElement>('[data-pinned-deck-action="move-up"]')!
    expect(moveUp).not.toBeNull()
    expect(document.body.querySelector('[data-pinned-deck-action="move-down"]')).toBeNull()
    await act(async () => {
      moveUp.click()
    })
    expect(decksMock.setPin).toHaveBeenCalledWith({ deck_id: 'd2', pinned: true, order: 0 })
    expect(decksMock.setPin).toHaveBeenCalledWith({ deck_id: 'd1', pinned: true, order: 1 })

    // Open context menu -> Rename label inline and commit.
    decksMock.setPin.mockClear()
    await act(async () => {
      row2Link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    const renameItem = document.body.querySelector<HTMLElement>('[data-pinned-deck-action="rename-label"]')!
    await act(async () => {
      renameItem.click()
    })
    const input = el.querySelector<HTMLInputElement>('[data-pinned-deck-rename-input="d2"]')!
    expect(input).not.toBeNull()
    await act(async () => {
      input.focus()
      const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!
      setter.call(input, 'Custom Ops')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    await act(async () => {
      input.blur()
    })
    expect(decksMock.setPin).toHaveBeenCalledWith({
      deck_id: 'd2',
      pinned: true,
      label: 'Custom Ops',
    })

    // Open context menu -> Unpin.
    decksMock.setPin.mockClear()
    const row1Link = el.querySelector<HTMLElement>('[data-pinned-deck="d1"]')!
    await act(async () => {
      row1Link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    const unpinItem = document.body.querySelector<HTMLElement>('[data-pinned-deck-action="unpin"]')!
    await act(async () => {
      unpinItem.click()
    })
    expect(decksMock.setPin).toHaveBeenCalledWith({ deck_id: 'd1', pinned: false })

    // DecksMenu popover row context menu exposes Pin to sidebar for unpinned decks.
    const onPin = vi.fn()
    await act(async () => {
      root.render(
        h(DecksMenu, {
          rows: [deck(3)],
          onNew: () => {},
          onPick: () => {},
          onPin,
        }),
      )
    })
    const popRow = el.querySelector<HTMLElement>('[data-deck="deck-3"]')!
    await act(async () => {
      popRow.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    const pinFromPop = document.body.querySelector<HTMLElement>('[data-deck-pop-pin="deck-3"]')!
    expect(pinFromPop).not.toBeNull()
    await act(async () => {
      pinFromPop.click()
    })
    expect(onPin).toHaveBeenCalledWith(expect.objectContaining({ id: 'deck-3' }))
  })
})
