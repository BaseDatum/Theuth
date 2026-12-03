import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { useSessions } from '@/store/sessions'
import { FRESH } from './slash'
import { reseedMountedHeights, Transcript } from './Transcript'

const apiMock = vi.hoisted(
  () =>
    new Proxy(
      {},
      {
        get: () => vi.fn(async () => null),
      },
    ),
)
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => apiMock }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: () => '/',
}))

type ObserverEntry = { cb: ResizeObserverCallback; targets: Set<Element> }
const observers = new Set<ObserverEntry>()
const OriginalRO = globalThis.ResizeObserver

let colWidth = 736
let rowHeightFor: (el: HTMLElement, width: number) => number = () => 80

class ControlledResizeObserver {
  private entry: ObserverEntry
  constructor(cb: ResizeObserverCallback) {
    this.entry = { cb, targets: new Set() }
    observers.add(this.entry)
  }
  observe(el: Element) {
    this.entry.targets.add(el)
    if (el instanceof HTMLElement && el.hasAttribute('data-index')) {
      Object.defineProperty(el, 'offsetHeight', {
        configurable: true,
        get: () => (colWidth > 0 ? rowHeightFor(el, colWidth) : 0),
      })
    }
  }
  unobserve(el: Element) {
    this.entry.targets.delete(el)
  }
  disconnect() {
    this.entry.targets.clear()
    observers.delete(this.entry)
  }
}

function makeResizeEntry(target: Element, width: number, height: number): ResizeObserverEntry {
  return {
    target,
    contentRect: { width, height } as DOMRectReadOnly,
    borderBoxSize: [{ inlineSize: width, blockSize: height }] as unknown as ReadonlyArray<ResizeObserverSize>,
    contentBoxSize: [{ inlineSize: width, blockSize: height }] as unknown as ReadonlyArray<ResizeObserverSize>,
    devicePixelContentBoxSize: [] as unknown as ReadonlyArray<ResizeObserverSize>,
  }
}

function flushObservers(predicate: (target: Element) => boolean, heightOf: (target: Element) => number) {
  for (const obs of [...observers]) {
    const entries: ResizeObserverEntry[] = []
    for (const target of obs.targets) {
      if (!target.isConnected || !predicate(target)) continue
      const h = heightOf(target)
      entries.push(makeResizeEntry(target, colWidth, h))
    }
    if (entries.length) obs.cb(entries, {} as ResizeObserver)
  }
}

describe('Transcript layout and resize measurement', () => {
  let root: Root | null = null
  let host: HTMLDivElement | null = null

  beforeEach(() => {
    vi.clearAllMocks()
    observers.clear()
    colWidth = 736
    rowHeightFor = () => 80
    globalThis.ResizeObserver = ControlledResizeObserver as unknown as typeof ResizeObserver
    window.ResizeObserver = ControlledResizeObserver as unknown as typeof ResizeObserver
  })

  afterEach(async () => {
    if (root) {
      await act(async () => root!.unmount())
      root = null
    }
    host?.remove()
    host = null
    observers.clear()
    globalThis.ResizeObserver = OriginalRO
    window.ResizeObserver = OriginalRO
    useSessions.getState().unload()
    document.body.innerHTML = ''
  })

  async function mountTranscript(
    session: string,
    entries: Array<{ role: 'user' | 'assistant'; text: string }>,
    heightFn: (el: HTMLElement, width: number) => number,
    initialWidth = 736,
  ) {
    colWidth = initialWidth
    rowHeightFor = heightFn
    useSessions.getState().ensure(session)
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    await act(async () => {
      root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(Transcript, { session }) as ReactNode)))
    })

    const scroller = host.querySelector<HTMLDivElement>('div.overflow-y-auto')!
    const column = scroller.querySelector<HTMLDivElement>(':scope > div > div')!
    expect(scroller).toBeTruthy()
    expect(column).toBeTruthy()

    let scrollTopVal = 0
    const getScrollHeight = () => Math.max(1200, Number.parseFloat(column.style.height) || 0)
    Object.defineProperties(scroller, {
      clientHeight: { configurable: true, get: () => 1200 },
      offsetHeight: { configurable: true, get: () => 1200 },
      clientWidth: { configurable: true, get: () => Math.max(colWidth, 0) },
      offsetWidth: { configurable: true, get: () => Math.max(colWidth, 0) },
      scrollHeight: { configurable: true, get: getScrollHeight },
      scrollTop: {
        configurable: true,
        get: () => scrollTopVal,
        set: (v: number) => {
          const max = Math.max(0, getScrollHeight() - 1200)
          scrollTopVal = Math.max(0, Math.min(Number(v) || 0, max))
        },
      },
    })
    Object.defineProperty(column, 'clientWidth', { configurable: true, get: () => colWidth })

    await act(async () => {
      useSessions.getState().loadHistory(
        session,
        {
          ...FRESH,
          running: false,
          history: entries.map((e, i) => ({
            role: e.role,
            text: e.text,
            turn: Math.floor(i / 2) + 1,
          })),
        } as never,
        'replace',
      )
    })

    // Fire scroller, column, and mounted row observers so initial layout settles at `initialWidth`.
    await act(async () => {
      flushObservers(
        (t) => t === scroller || t === column || t.hasAttribute('data-index'),
        (t) => (t === scroller ? 1200 : t.hasAttribute('data-index') ? (colWidth > 0 ? rowHeightFor(t as HTMLElement, colWidth) : 0) : Number.parseFloat(column.style.height) || 0),
      )
    })
    await act(async () => {
      flushObservers(
        (t) => t.hasAttribute('data-index'),
        (t) => (colWidth > 0 ? rowHeightFor(t as HTMLElement, colWidth) : 0),
      )
    })

    const readLayout = () => {
      const items = [...column.querySelectorAll<HTMLDivElement>('div[data-index]')]
        .map((el) => {
          const m = /translateY\((-?\d+(?:\.\d+)?)px\)/.exec(el.style.transform)
          return {
            el,
            index: Number(el.dataset.index),
            y: m ? Number(m[1]) : Number.NaN,
            h: rowHeightFor(el, colWidth > 0 ? colWidth : initialWidth),
            text: el.textContent?.trim() ?? '',
          }
        })
        .sort((a, b) => a.index - b.index)
      return { totalHeight: Number.parseFloat(column.style.height), items }
    }

    const resizeColumnOnly = async (nextWidth: number) => {
      colWidth = nextWidth
      await act(async () => {
        flushObservers(
          (t) => t === column,
          () => Number.parseFloat(column.style.height) || 0,
        )
      })
    }

    const fireAllRowObservers = async () => {
      await act(async () => {
        flushObservers(
          (t) => t.hasAttribute('data-index'),
          (t) => (colWidth > 0 ? rowHeightFor(t as HTMLElement, colWidth) : 0),
        )
      })
    }

    return { scroller, column, readLayout, resizeColumnOnly, fireAllRowObservers }
  }

  function expectTightNonOverlappingLayout(
    items: Array<{ index: number; y: number; h: number }>,
    totalHeight: number,
  ) {
    expect(items.length).toBeGreaterThan(0)
    let expectedY = 0
    for (const item of items) {
      expect(item.y).toBe(expectedY)
      expectedY += item.h
    }
    expect(totalHeight).toBe(expectedY)
  }

  test('width bucket change reseeds mounted row heights so rows stay tightly stacked with no gaps or overlaps', async () => {
    // Row 0: short user bubble (48px real vs 96px estimate floor -> would leave a 48px blank gap if reset to estimate)
    // Row 1: tall assistant message (380px real vs ~130px estimate -> would overlap row 2 if reset to estimate)
    // Row 2: reflowing assistant message (180px wide -> 260px narrow)
    // Row 3: short user bubble (52px real vs 96px floor)
    const heightsByText = (el: HTMLElement, w: number): number => {
      const txt = el.textContent ?? ''
      if (txt.includes('short-user-1')) return 48
      if (txt.includes('tall-assistant-1')) return 380
      if (txt.includes('reflow-assistant-2')) return w <= 544 ? 260 : 180
      if (txt.includes('short-user-2')) return 52
      return 64
    }

    const { readLayout, resizeColumnOnly } = await mountTranscript(
      'sess-layout-width-change',
      [
        { role: 'user', text: 'short-user-1' },
        { role: 'assistant', text: 'tall-assistant-1' },
        { role: 'assistant', text: 'reflow-assistant-2' },
        { role: 'user', text: 'short-user-2' },
      ],
      heightsByText,
      736,
    )

    const wide = readLayout()
    expect(wide.items.map((i) => i.h)).toEqual([48, 380, 180, 52])
    expectTightNonOverlappingLayout(wide.items, wide.totalHeight)

    // Opening a side panel shrinks the column from 736px to 512px (new width bucket).
    // Crucially, do NOT fire individual row ResizeObservers (rows whose height didn't change never emit RO in real browsers).
    await resizeColumnOnly(512)

    const narrow = readLayout()
    expect(narrow.items.map((i) => i.h)).toEqual([48, 380, 260, 52])
    expectTightNonOverlappingLayout(narrow.items, narrow.totalHeight)

    // Toggling back to wide (1184px) keeps tight adjacency with zero gaps/overlaps.
    await resizeColumnOnly(1184)

    const expanded = readLayout()
    expect(expanded.items.map((i) => i.h)).toEqual([48, 380, 180, 52])
    expectTightNonOverlappingLayout(expanded.items, expanded.totalHeight)
  })

  test('appending a user message after a width change below an underestimated assistant row never overlaps it', async () => {
    const S = 'sess-layout-dictate-append'
    // Assistant message is much taller (420px) than its estimate (~130px).
    const heightsByText = (el: HTMLElement): number => {
      const txt = el.textContent ?? ''
      if (txt.includes('initial question')) return 48
      if (txt.includes('long structured answer')) return 420
      if (txt.includes('dictated follow up')) return 54
      return 64
    }

    const { readLayout, resizeColumnOnly } = await mountTranscript(
      S,
      [
        { role: 'user', text: 'initial question' },
        { role: 'assistant', text: 'long structured answer' },
      ],
      heightsByText,
      736,
    )

    const before = readLayout()
    expect(before.items.map((i) => i.h)).toEqual([48, 420])
    expectTightNonOverlappingLayout(before.items, before.totalHeight)

    // Side panel opens (width bucket change 736 -> 528); assistant row's own RO does not fire.
    await resizeColumnOnly(528)

    // User dictates and sends a new message: new row appends directly below the 420px assistant row.
    await act(async () => {
      useSessions.getState().markSent(S, 'dictated follow up')
    })

    const after = readLayout()
    expect(after.items).toHaveLength(3)
    expect(after.items.map((i) => i.h)).toEqual([48, 420, 54])
    expectTightNonOverlappingLayout(after.items, after.totalHeight)
    // Specifically verify the new user bubble starts at 48 + 420 = 468, never on top of the assistant message.
    expect(after.items[2]!.y).toBe(468)
  })

  test('clientWidth 0 round-trip (hidden tab) preserves measured row heights and layout', async () => {
    const heightsByText = (el: HTMLElement): number => {
      const txt = el.textContent ?? ''
      if (txt.includes('msg-a')) return 44
      if (txt.includes('msg-b')) return 350
      if (txt.includes('msg-c')) return 56
      return 64
    }

    const { readLayout, resizeColumnOnly, fireAllRowObservers } = await mountTranscript(
      'sess-layout-hidden-tab',
      [
        { role: 'user', text: 'msg-a' },
        { role: 'assistant', text: 'msg-b' },
        { role: 'user', text: 'msg-c' },
      ],
      heightsByText,
      736,
    )

    const initial = readLayout()
    expect(initial.items.map((i) => i.h)).toEqual([44, 350, 56])
    expectTightNonOverlappingLayout(initial.items, initial.totalHeight)

    // Tab becomes hidden: clientWidth drops to 0 and both column + row ResizeObservers report 0.
    await resizeColumnOnly(0)
    await fireAllRowObservers()

    const whileHidden = readLayout()
    expect(whileHidden.items.map((i) => i.y)).toEqual([0, 44, 394])
    expect(whileHidden.totalHeight).toBe(450)

    // Tab returns at the same width (736): all measured heights remain intact without regressing to estimates.
    await resizeColumnOnly(736)

    const restored = readLayout()
    expect(restored.items.map((i) => i.h)).toEqual([44, 350, 56])
    expectTightNonOverlappingLayout(restored.items, restored.totalHeight)
  })

  test('same-length key swap invalidates cached key mappings and measures live heights immediately', async () => {
    const S = 'sess-layout-key-swap'
    const heightsByText = (el: HTMLElement): number => {
      const txt = el.textContent ?? ''
      if (txt.includes('old-1')) return 48
      if (txt.includes('old-2')) return 340
      if (txt.includes('old-3')) return 52
      if (txt.includes('new-1')) return 210
      if (txt.includes('new-2')) return 46
      if (txt.includes('new-3')) return 290
      return 64
    }

    const { readLayout } = await mountTranscript(
      S,
      [
        { role: 'user', text: 'old-1' },
        { role: 'assistant', text: 'old-2' },
        { role: 'user', text: 'old-3' },
      ],
      heightsByText,
      736,
    )

    const before = readLayout()
    expect(before.items.map((i) => i.h)).toEqual([48, 340, 52])
    expectTightNonOverlappingLayout(before.items, before.totalHeight)

    // Replace with 3 completely different keys (same rows.length = 3) at the same width.
    await act(async () => {
      useSessions.getState().loadHistory(
        S,
        {
          ...FRESH,
          running: false,
          history: [
            { role: 'user', text: 'new-1', turn: 1 },
            { role: 'assistant', text: 'new-2', turn: 1 },
            { role: 'user', text: 'new-3', turn: 2 },
          ],
        } as never,
        'replace',
      )
    })

    const after = readLayout()
    expect(after.items.map((i) => i.h)).toEqual([210, 46, 290])
    expectTightNonOverlappingLayout(after.items, after.totalHeight)
  })

  test('reseedMountedHeights skips disconnected and zero-height nodes and reseeds connected rows after measure()', () => {
    const connected = document.createElement('div')
    connected.dataset.index = '0'
    Object.defineProperty(connected, 'offsetHeight', { configurable: true, value: 245.4 })
    document.body.append(connected)

    const zero = document.createElement('div')
    zero.dataset.index = '1'
    Object.defineProperty(zero, 'offsetHeight', { configurable: true, value: 0 })
    document.body.append(zero)

    const detached = document.createElement('div')
    detached.dataset.index = '2'
    Object.defineProperty(detached, 'offsetHeight', { configurable: true, value: 180 })

    const itemSizeCache = new Map<string | number | bigint, number>([
      ['k0', 100],
      ['k1', 110],
      ['k2', 120],
      ['unmounted', 130],
    ])
    const elementsCache = new Map<string | number | bigint, Element>([
      ['stale-key-0', connected],
      ['k1', zero],
      ['k2', detached],
    ])
    const calls: string[] = []
    const v = {
      elementsCache,
      itemSizeCache,
      indexFromElement: (el: Element) => Number(el.getAttribute('data-index') ?? -1),
      measure: () => {
        calls.push('measure')
        itemSizeCache.clear()
      },
    }
    const fresh = new Set<string>()
    const count = reseedMountedHeights(v, [{ key: 'k0' }, { key: 'k1' }, { key: 'k2' }], fresh)

    expect(calls).toEqual(['measure'])
    expect(count).toBe(1)
    expect([...itemSizeCache.entries()]).toEqual([['k0', 245]])
    expect([...fresh]).toEqual(['k0'])
  })
})
