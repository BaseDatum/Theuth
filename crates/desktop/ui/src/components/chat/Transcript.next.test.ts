import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { useSessions } from '@/store/sessions'
import { FRESH } from './slash'
import { Transcript } from './Transcript'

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


const SESSION_NEXT = 'sess-next-below-reply'
const wait = (ms: number) => new Promise<void>((r) => setTimeout(r, ms))

describe('Transcript: the Next: block stays below the last reply', () => {
  let root: Root | null = null
  let host: HTMLDivElement | null = null

  beforeEach(() => {
    vi.clearAllMocks()
    observers.clear()
    colWidth = 736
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

  async function mount(session: string, texts: string[]) {
    useSessions.getState().ensure(session)
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    await act(async () => {
      root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(Transcript, { session, next: true }) as ReactNode)))
    })
    const scroller = host.querySelector<HTMLDivElement>('div.overflow-y-auto')!
    const column = scroller.querySelector<HTMLDivElement>(':scope > div > div')!
    Object.defineProperties(scroller, {
      clientHeight: { configurable: true, get: () => 600 },
      offsetHeight: { configurable: true, get: () => 600 },
      clientWidth: { configurable: true, get: () => colWidth },
      scrollHeight: { configurable: true, get: () => Math.max(600, Number.parseFloat(column.style.height) || 0) },
    })
    Object.defineProperty(column, 'clientWidth', { configurable: true, get: () => colWidth })
    const load = (all: string[]) =>
      act(async () => {
        useSessions.getState().loadHistory(
          session,
          { ...FRESH, running: false, history: all.map((text, i) => ({ role: i % 2 ? 'assistant' : 'user', text, turn: Math.floor(i / 2) + 1 })) } as never,
          'replace',
        )
      })
    await load(texts)
    await act(async () => {
      useSessions.setState((s) => ({ sessions: { ...s.sessions, [session]: { ...s.sessions[session]!, suggestions: ['one', 'two'] } } }))
    })
    const fireRows = () =>
      act(async () => {
        flushObservers(
          (t) => t.hasAttribute('data-index'),
          (t) => rowHeightFor(t as HTMLElement, colWidth),
        )
      })
    const fireColumn = () =>
      act(async () => {
        flushObservers(
          (t) => t === column,
          () => Number.parseFloat(column.style.height) || 0,
        )
      })
    await act(async () => {
      flushObservers(
        (t) => t === scroller || t === column,
        (t) => (t === scroller ? 600 : Number.parseFloat(column.style.height) || 0),
      )
    })
    await fireRows()
    /** Live bottom edge of the rows, from the heights the (faked) layout reports. */
    const liveBottom = () => {
      let y = 0
      for (const el of [...column.querySelectorAll<HTMLElement>('div[data-index]')].sort((a, b) => Number(a.dataset.index) - Number(b.dataset.index))) y += rowHeightFor(el, colWidth)
      return y
    }
    /** What the in-flow footer is pushed down by: the column's box. */
    const columnBox = () => Math.max(Number.parseFloat(column.style.height) || 0, Number.parseFloat(column.style.minHeight) || 0)
    return { scroller, column, fireRows, fireColumn, load, liveBottom, columnBox }
  }

  test('a row that reflows after the width-change reseed, with no observer entry, never leaves Next: over the reply', async () => {
    let last = 200
    rowHeightFor = (el) => ((el.textContent ?? '').includes('long reply') ? last : 60)
    const { column, fireColumn, liveBottom, columnBox } = await mount(SESSION_NEXT, ['question', 'long reply'])
    expect(columnBox()).toBe(liveBottom())
    expect(column.parentElement!.querySelector('[data-next-slot]')).toBeTruthy()

    // The side panel closes: new bucket. The reseed reads the row mid-reflow (300)…
    colWidth = 1184
    last = 300
    await fireColumn()
    // …then markdown / code finishes laying out (520) and the row's own observer reports nothing.
    last = 520
    await act(async () => {
      await wait(450)
    })

    expect(liveBottom()).toBe(60 + 520)
    expect(Number.parseFloat(column.style.height)).toBe(liveBottom())
  })

  test('a stale-short column grows to the last mounted row on the next commit', async () => {
    let last = 200
    rowHeightFor = (el) => ((el.textContent ?? '').includes('long reply') ? last : 60)
    const { column, load, fireColumn, liveBottom, columnBox } = await mount(SESSION_NEXT, ['question', 'long reply'])
    colWidth = 1184
    await fireColumn()
    last = 520
    // Any commit (a note, a status line, a new suggestion) while the cached height is stale.
    await load(['question', 'long reply'])
    expect(columnBox()).toBeGreaterThanOrEqual(liveBottom())
    expect(column.parentElement!.querySelector('[data-next-slot]')).toBeTruthy()
  })

  test('streaming growth keeps the footer at or below the last row without extra min-height', async () => {
    let last = 100
    rowHeightFor = (el) => ((el.textContent ?? '').includes('stream') ? last : 60)
    const { column, load, fireRows, liveBottom, columnBox } = await mount(SESSION_NEXT, ['question', 'stream'])
    for (const h of [140, 220, 340]) {
      last = h
      await load(['question', `stream ${h}`])
      await fireRows()
      expect(columnBox()).toBeGreaterThanOrEqual(liveBottom())
      expect(Number.parseFloat(column.style.height)).toBe(liveBottom())
      expect(column.style.minHeight).toBe('')
    }
    const slot = column.parentElement!.querySelector('[data-next-slot]')!
    expect(column.compareDocumentPosition(slot) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })
})
