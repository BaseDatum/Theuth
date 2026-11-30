import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import type { VirtualItem } from '@tanstack/react-virtual'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { useSessions } from '@/store/sessions'
import { requestFollowBottom, useTranscriptFollow } from './follow'
import { FRESH } from './slash'
import { computePrependOverflow, mergeVisibleAndDeferred, nextStuckOnScroll, REPIN_GAP, Transcript } from './Transcript'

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
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn(), useRouterState: () => '/' }))

const item = (index: number, key = `k${index}`): VirtualItem => ({
  key,
  index,
  start: index * 100,
  end: (index + 1) * 100,
  size: 100,
  lane: 0,
})

describe('Transcript scroll-pinning and anchor helpers', () => {
  test('nextStuckOnScroll: any upward user scroll immediately unsticks even within 80 px or REPIN_GAP', () => {
    // User at bottom (top=900), scrolls up 5 px (gap=5 <= 24 and <= 80): MUST immediately unstick!
    expect(nextStuckOnScroll(true, 900, 895, 5)).toBe(false)
    expect(nextStuckOnScroll(true, 900, 840, 60)).toBe(false)
  })

  test('nextStuckOnScroll: downward scroll re-pins ONLY when gap <= REPIN_GAP (24 px)', () => {
    expect(REPIN_GAP).toBe(24)
    expect(nextStuckOnScroll(false, 800, 870, 30)).toBe(false)
    expect(nextStuckOnScroll(false, 870, 876, 24)).toBe(true)
    expect(nextStuckOnScroll(false, 876, 900, 0)).toBe(true)
  })

  test('nextStuckOnScroll: unchanged scrollTop (content growth / viewport shrink) never flips stuck from true to false', () => {
    // Content grew by 300 px while pinned (gap is now 300, top did not change): stays pinned!
    expect(nextStuckOnScroll(true, 900, 900, 300)).toBe(true)
    // Unstuck and content grew with unchanged top: stays unstuck!
    expect(nextStuckOnScroll(false, 400, 400, 10)).toBe(false)
  })

  test('computePrependOverflow: returns positive remainder only when prepended height exceeds slack', () => {
    expect(computePrependOverflow(1200, 2000)).toBe(0)
    expect(computePrependOverflow(2000, 2000)).toBe(0)
    expect(computePrependOverflow(3400, 2000)).toBe(1400)
    expect(computePrependOverflow(500, 0)).toBe(500)
  })

  test('mergeVisibleAndDeferred: produces ONE sorted keyed array with no duplicates across urgent and deferred ranges', () => {
    const cache = Array.from({ length: 10 }, (_, i) => item(i))
    const indexOf = new Map(cache.map((it) => [String(it.key), it.index]))
    // Visible window [4..6], deferred lookahead includes overlapping index 5 plus lookahead 1, 2, 8, 9
    const merged = mergeVisibleAndDeferred(cache, 4, 6, ['k8', 'k2', 'k5', 'k1', 'k9'], indexOf, cache)
    expect(merged.map((it) => it.index)).toEqual([1, 2, 4, 5, 6, 8, 9])

    // When index 2 crosses into urgent [2..6], it stays in the exact same unified array at the exact same key order.
    const nextMerged = mergeVisibleAndDeferred(cache, 2, 6, ['k8', 'k1', 'k9'], indexOf, cache)
    expect(nextMerged.map((it) => it.index)).toEqual([1, 2, 3, 4, 5, 6, 8, 9])
  })

  test('nextStuckOnScroll: browser shrink-clamp while pinned at bottom stays pinned, real upward scroll still unsticks', () => {
    // Pinned at bottom (maxTop=1496, top=1496); content shrinks (e.g. NextSteps removed or bubble measured shorter
    // than 96px estimate) to maxTop=1448 and browser clamps scrollTop down to 1448 (gap=0): MUST stay pinned!
    expect(nextStuckOnScroll(true, 1496, 1448, 0, REPIN_GAP, 1496, 1448)).toBe(true)
    expect(nextStuckOnScroll(true, 1496, 1447, 1, REPIN_GAP, 1496, 1448)).toBe(true)
    // Same maxTop (no shrink): even a 1px upward scroll immediately unsticks!
    expect(nextStuckOnScroll(true, 1496, 1495, 1, REPIN_GAP, 1496, 1496)).toBe(false)
    // Shrink happened, AND user also scrolled up past bottom (gap=10 > 2): unsticks!
    expect(nextStuckOnScroll(true, 1496, 1438, 10, REPIN_GAP, 1496, 1448)).toBe(false)
    // Already unstuck: a shrink never re-pins.
    expect(nextStuckOnScroll(false, 1496, 1448, 0, REPIN_GAP, 1496, 1448)).toBe(false)
  })
})

describe('Transcript send-to-bottom follow and user scroll-up override', () => {
  let root: Root | null = null
  let host: HTMLDivElement | null = null

  afterEach(async () => {
    if (root) {
      await act(async () => root!.unmount())
      root = null
    }
    host?.remove()
    host = null
    useTranscriptFollow.setState({ by: {} })
    useSessions.getState().unload()
  })

  /** Attach browser-like clamping `scrollTop` / `scrollHeight` / `clientHeight` to the transcript's scroller div. */
  function instrumentScroller(el: HTMLDivElement, initialHeight: number, clientHeight = 600) {
    let sh = initialHeight
    let ch = clientHeight
    let st = 0
    Object.defineProperties(el, {
      scrollHeight: { configurable: true, get: () => sh },
      clientHeight: { configurable: true, get: () => ch },
      scrollTop: {
        configurable: true,
        get: () => st,
        set: (v: number) => {
          const max = Math.max(0, sh - ch)
          st = Math.max(0, Math.min(Number(v) || 0, max))
        },
      },
    })
    const flushRafs = () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
      })
    return {
      get top() {
        return st
      },
      setHeight(next: number) {
        const prevTop = st
        sh = next
        const max = Math.max(0, sh - ch)
        if (st > max) {
          st = max
          if (st !== prevTop) el.dispatchEvent(new Event('scroll'))
        }
      },
      scrollToUser(nextTop: number) {
        const max = Math.max(0, sh - ch)
        st = Math.max(0, Math.min(nextTop, max))
        el.dispatchEvent(new Event('scroll'))
      },
      wheelUp(deltaY = -60) {
        el.dispatchEvent(new window.WheelEvent('wheel', { deltaY, bubbles: true }))
      },
      flushRafs,
    }
  }

  async function mountTranscript(
    session: string,
    entries: Array<{ role: 'user' | 'assistant'; text: string }>,
    initialHeight: number,
    running = false,
  ) {
    useSessions.getState().ensure(session)
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    await act(async () => {
      root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(Transcript, { session }) as ReactNode)))
    })
    const scroller = host.querySelector<HTMLDivElement>('div.overflow-y-auto')!
    expect(scroller).toBeTruthy()
    const dom = instrumentScroller(scroller, initialHeight, 600)
    await act(async () => {
      useSessions.getState().loadHistory(
        session,
        {
          ...FRESH,
          running,
          entries: entries.map((e, i) => ({
            seq: i + 1,
            kind: e.role === 'user' ? { type: 'user', text: e.text, turn: Math.floor(i / 2) + 1 } : { type: 'assistant', text: e.text, turn: Math.floor(i / 2) + 1 },
          })),
        } as never,
        'replace',
      )
    })
    return {
      dom,
      scroller,
      scrollBtn: () => host!.querySelector<HTMLButtonElement>('button[aria-label="Scroll to bottom"]'),
    }
  }

  test('send from scrolled-up state pins to bottom, survives post-send shrink-clamp, follows thinking + streaming; user scroll-up stops following', async () => {
    const S = 'sess-send-follow'
    const { dom, scrollBtn } = await mountTranscript(
      S,
      [
        { role: 'user', text: 'first question' },
        { role: 'assistant', text: 'first answer' },
        { role: 'user', text: 'second question' },
        { role: 'assistant', text: 'second answer' },
      ],
      2000,
    )

    // Land pinned at bottom when history loads.
    expect(dom.top).toBe(1400)
    expect(scrollBtn()).toBeNull()
    await act(async () => dom.flushRafs())

    // User scrolls up to read history -> unstuck, Scroll-to-bottom button appears.
    await act(async () => {
      dom.wheelUp(-80)
      dom.scrollToUser(400)
    })
    expect(dom.top).toBe(400)
    expect(scrollBtn()).not.toBeNull()

    // Background content growth while user reads history MUST NOT jump scrollTop (3e3364a36 invariant).
    await act(async () => {
      dom.setHeight(2200)
      useSessions.getState().applyEvents([{ type: 'TextDelta', session: S, turn: 't2', text: ' trailing chunk' }])
    })
    expect(dom.top).toBe(400)
    expect(scrollBtn()).not.toBeNull()

    // User sends a new message -> composer signals requestFollowBottom + markSent; transcript pins & jumps to bottom.
    await act(async () => {
      dom.setHeight(2296)
      requestFollowBottom(S)
      useSessions.getState().markSent(S, 'follow me')
    })
    expect(dom.top).toBe(1696)
    expect(scrollBtn()).toBeNull()
    await act(async () => dom.flushRafs())

    // Post-send shrink-clamp (e.g. NextSteps unmounting / short user bubble measuring 48px instead of 96px estimate):
    // browser clamps scrollTop downward while still at the bottom -> MUST stay pinned!
    await act(async () => {
      dom.setHeight(2200)
    })
    expect(dom.top).toBe(1600)
    expect(scrollBtn()).toBeNull()

    // Assistant starts thinking and streams response -> transcript follows every growth to the bottom.
    await act(async () => {
      dom.setHeight(2244)
      useSessions.getState().applyEvents([
        { type: 'TurnStarted', session: S, turn: 't3', text: 'follow me', model: 'm', turn_seq: 3 },
      ])
    })
    expect(dom.top).toBe(1644)
    expect(scrollBtn()).toBeNull()

    await act(async () => {
      dom.setHeight(2600)
      useSessions.getState().applyEvents([
        { type: 'TextDelta', session: S, turn: 't3', text: 'Streaming assistant reply...' },
      ])
    })
    expect(dom.top).toBe(2000)
    expect(scrollBtn()).toBeNull()
    await act(async () => dom.flushRafs())

    // User scrolls up after send while assistant is still streaming -> immediately stops following.
    await act(async () => {
      dom.wheelUp(-60)
      dom.scrollToUser(1800)
    })
    expect(dom.top).toBe(1800)
    expect(scrollBtn()).not.toBeNull()

    // Further streaming deltas MUST NOT pull the user back down.
    await act(async () => {
      dom.setHeight(3100)
      useSessions.getState().applyEvents([
        { type: 'TextDelta', session: S, turn: 't3', text: ' more streamed tokens below the viewport.' },
      ])
    })
    expect(dom.top).toBe(1800)
    expect(scrollBtn()).not.toBeNull()
  })

  test('already pinned at bottom: send with shrink-clamp (NextSteps cleared / shorter bubble) stays pinned and follows thinking + streaming', async () => {
    const S = 'sess-pinned-shrink'
    const { dom, scrollBtn } = await mountTranscript(
      S,
      [
        { role: 'user', text: 'hello' },
        { role: 'assistant', text: 'world' },
      ],
      2000,
    )
    expect(dom.top).toBe(1400)
    expect(scrollBtn()).toBeNull()
    await act(async () => dom.flushRafs())

    // User sends while already pinned at bottom; estimated user bubble raises height to 2096.
    await act(async () => {
      dom.setHeight(2096)
      requestFollowBottom(S)
      useSessions.getState().markSent(S, 'hi')
    })
    expect(dom.top).toBe(1496)
    await act(async () => dom.flushRafs())

    // Bubble measures 48px instead of 96px AND NextSteps unmounts (-80px) -> browser clamps scrollTop down to 1368.
    await act(async () => {
      dom.setHeight(1968)
    })
    expect(dom.top).toBe(1368)
    expect(scrollBtn()).toBeNull()

    // Thinking row + streamed answer grow below -> transcript MUST still be pinned and follow them!
    await act(async () => {
      dom.setHeight(2020)
      useSessions.getState().applyEvents([
        { type: 'TurnStarted', session: S, turn: 't2', text: 'hi', model: 'm', turn_seq: 2 },
      ])
    })
    expect(dom.top).toBe(1420)
    await act(async () => {
      dom.setHeight(2400)
      useSessions.getState().applyEvents([
        { type: 'TextDelta', session: S, turn: 't2', text: 'Here is the streamed response.' },
      ])
    })
    expect(dom.top).toBe(1800)
    expect(scrollBtn()).toBeNull()
  })

  test('steer / send while running (no user entry appended yet) pins to bottom and follows streaming', async () => {
    const S = 'sess-steer-follow'
    const { dom, scrollBtn } = await mountTranscript(
      S,
      [
        { role: 'user', text: 'start long task' },
        { role: 'assistant', text: 'working on it...' },
      ],
      2000,
      true,
    )
    expect(dom.top).toBe(1400)
    await act(async () => dom.flushRafs())

    // User scrolls up during the running turn.
    await act(async () => {
      dom.wheelUp(-50)
      dom.scrollToUser(300)
    })
    expect(dom.top).toBe(300)
    expect(scrollBtn()).not.toBeNull()

    // User steers via composer (queues InputQueued + emits requestFollowBottom, without appending a user entry yet).
    await act(async () => {
      requestFollowBottom(S)
      useSessions.getState().applyEvents([{ type: 'InputQueued', session: S, id: 'q1', text: 'actually focus on X', defer: false }])
    })
    expect(dom.top).toBe(1400)
    expect(scrollBtn()).toBeNull()

    // Subsequent streaming output continues to be followed.
    await act(async () => {
      dom.setHeight(2500)
      useSessions.getState().applyEvents([{ type: 'TextDelta', session: S, turn: 't1', text: 'Focusing on X now.' }])
    })
    expect(dom.top).toBe(1900)
    expect(scrollBtn()).toBeNull()
  })
})
