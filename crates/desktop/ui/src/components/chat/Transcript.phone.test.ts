// Phone overflow guard: a wide markdown table, code block or json-render table in an assistant reply must never widen
// the message column. jsdom has no layout, so this pins the class contract along the ancestor chain: every flex-row or
// grid item from the transcript down to the message is clamped (`min-w-0`, or an overflow other than visible), the
// table sits in its own `overflow-x-auto` wrapper, and prose wraps anywhere. The 390 px render of the real components
// (scrollerClientW 500 -> 390, paragraph right edge 484 -> 374) was measured in headless Chrome when this was added.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { useTranscriptWidth } from '@/lib/transcript-width'
import { useSessions } from '@/store/sessions'
import { FRESH } from './slash'
import { Transcript } from './Transcript'

const apiMock = vi.hoisted(() => new Proxy({}, { get: () => vi.fn(async () => null) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => apiMock }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: () => '/',
}))

type ObserverEntry = { cb: ResizeObserverCallback; targets: Set<Element> }
const observers = new Set<ObserverEntry>()
const OriginalRO = globalThis.ResizeObserver
const PHONE = 390

class ControlledResizeObserver {
  private entry: ObserverEntry
  constructor(cb: ResizeObserverCallback) {
    this.entry = { cb, targets: new Set() }
    observers.add(this.entry)
  }
  observe(el: Element) {
    this.entry.targets.add(el)
    if (el instanceof HTMLElement && el.hasAttribute('data-index')) Object.defineProperty(el, 'offsetHeight', { configurable: true, get: () => 400 })
  }
  unobserve(el: Element) {
    this.entry.targets.delete(el)
  }
  disconnect() {
    this.entry.targets.clear()
    observers.delete(this.entry)
  }
}

function flush(predicate: (target: Element) => boolean, height: number) {
  for (const obs of [...observers]) {
    const entries: ResizeObserverEntry[] = []
    for (const target of obs.targets) {
      if (!target.isConnected || !predicate(target)) continue
      entries.push({
        target,
        contentRect: { width: PHONE, height } as DOMRectReadOnly,
        borderBoxSize: [{ inlineSize: PHONE, blockSize: height }] as unknown as ReadonlyArray<ResizeObserverSize>,
        contentBoxSize: [{ inlineSize: PHONE, blockSize: height }] as unknown as ReadonlyArray<ResizeObserverSize>,
        devicePixelContentBoxSize: [] as unknown as ReadonlyArray<ResizeObserverSize>,
      })
    }
    if (entries.length) obs.cb(entries, {} as ResizeObserver)
  }
}

const REPLY = [
  'The log markers for older turns keep the shape of the work:',
  '',
  '| The log markers for older turns | Each one gives tool names and counts |',
  '| --- | --- |',
  '| `[turn 41 elided]` | e.g. python×780, shell×120, read_file×90, search_web×14 and so on and so forth |',
  '',
  'Plain prose after the table: the transcript keeps every turn, but the older ones collapse into a single marker so the model sees the shape of the work.',
  '',
  'A long unbroken token: python×780python×780python×780python×780python×780 and https://example.com/a/very/long/path/that/never/breaks/anywhere/at/all',
].join('\n')

const classes = (el: Element) => new Set((el.getAttribute('class') ?? '').split(/\s+/).filter(Boolean))
/** Tailwind `flex` (a row) or `grid`; `flex-col` has no automatic minimum width on the cross axis. */
const rowOrGrid = (el: Element) => {
  const c = classes(el)
  return (c.has('flex') || c.has('inline-flex') || c.has('grid')) && !c.has('flex-col')
}
const clamped = (el: Element) => {
  const c = classes(el)
  return [...c].some((t) => t === 'min-w-0' || /^overflow(-x)?-(hidden|auto|scroll|clip)$/.test(t))
}

describe('Transcript at a phone width: a wide child never widens the message column', () => {
  let root: Root | null = null
  let host: HTMLDivElement | null = null

  beforeEach(() => {
    observers.clear()
    globalThis.ResizeObserver = ControlledResizeObserver as unknown as typeof ResizeObserver
    window.ResizeObserver = ControlledResizeObserver as unknown as typeof ResizeObserver
  })

  afterEach(async () => {
    if (root) await act(async () => root!.unmount())
    root = null
    host?.remove()
    host = null
    observers.clear()
    globalThis.ResizeObserver = OriginalRO
    window.ResizeObserver = OriginalRO
    useSessions.getState().unload()
    document.body.innerHTML = ''
  })

  test.each([false, true])(
    'wide session mode %s: every flex or grid item from the pane row to the table is clamped, prose wraps anywhere, the table scrolls in its own box',
    async (wide) => {
      const session = `sess-phone-overflow-${wide}`
      useTranscriptWidth.getState().setWide(session, wide)
      useSessions.getState().ensure(session)
      host = document.createElement('div')
      document.body.append(host)
      root = createRoot(host)
      const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
      // LiveSession's own nesting around the transcript: a flex row inside a flex column inside a flex row.
      const pane = h('div', { className: 'flex min-h-0 min-w-0 flex-1', 'data-pane-row': '' }, h(Transcript, { session, next: true }))
      await act(async () => {
        root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, pane as ReactNode)))
      })
      const scroller = host.querySelector<HTMLDivElement>('div.overflow-y-auto')!
      const column = scroller.querySelector<HTMLDivElement>(':scope > div > div')!
      Object.defineProperties(scroller, {
        clientHeight: { configurable: true, get: () => 800 },
        offsetHeight: { configurable: true, get: () => 800 },
        clientWidth: { configurable: true, get: () => PHONE },
        scrollHeight: { configurable: true, get: () => Math.max(800, Number.parseFloat(column.style.height) || 0) },
      })
      Object.defineProperty(column, 'clientWidth', { configurable: true, get: () => PHONE })
      await act(async () => {
        useSessions.getState().loadHistory(
          session,
          { ...FRESH, running: false, history: [{ role: 'user', text: 'what are the markers?', turn: 1 }, { role: 'assistant', text: REPLY, turn: 1 }] } as never,
          'replace',
        )
      })
      await act(async () => {
        useSessions.setState((s) => ({ sessions: { ...s.sessions, [session]: { ...s.sessions[session]!, suggestions: ['one', 'two'] } } }))
      })
      await act(async () => flush((t) => t === scroller || t === column, 800))
      await act(async () => flush((t) => t.hasAttribute('data-index'), 400))

      const table = host.querySelector<HTMLElement>('[data-streamdown="table"]')
      expect(table, 'the reply renders a markdown table').toBeTruthy()
      const prose = [...host.querySelectorAll<HTMLElement>('[data-index] p')]
      expect(prose.length).toBeGreaterThanOrEqual(2)
      expect(host.querySelector('[data-next-steps]')).toBeTruthy()

      // The table lives in a horizontal scroller that is inside the message row.
      const scrollBox = table!.closest('.overflow-x-auto')
      expect(scrollBox, 'table inside an overflow-x-auto wrapper').toBeTruthy()
      expect(scrollBox!.closest('[data-index]'), 'that wrapper is inside the row').toBeTruthy()

      // Every flex-row / grid item between the table and the pane row is clamped to its container.
      const chain: Element[] = []
      for (let el: Element | null = table!; el && el !== host; el = el.parentElement) chain.push(el)
      const paneRow = host.querySelector('[data-pane-row]')!
      expect(chain).toContain(paneRow)
      const unclamped = chain.filter((el) => el.parentElement && rowOrGrid(el.parentElement) && !clamped(el) && el !== table).map((el) => `${el.tagName}.${el.getAttribute('class')}`)
      expect(unclamped, 'flex/grid items without min-w-0 or overflow').toEqual([])

      // The scroller's own content: prose and the "Next:" block wrap at the column, whatever the table needs.
      for (const p of prose) expect(p.closest('.wrap-anywhere'), 'prose inherits overflow-wrap:anywhere').toBeTruthy()
      expect(host.querySelector('[data-next-steps]')!.closest('.wrap-anywhere')).toBeTruthy()
      expect(classes(scroller).has('overflow-x-hidden')).toBe(true)

      // Wide mode only raises the `md:` cap; below it the column is the pane's width (no new narrower caps).
      expect(classes(column).has('w-full')).toBe(true)
      expect(classes(column).has(wide ? 'md:max-w-[1229px]' : 'md:max-w-[768px]')).toBe(true)
      expect([...classes(column)].filter((t) => /^max-w-/.test(t))).toEqual([])
    },
    20_000,
  )
})
