import '../settings/test-dom'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Platform from '@/lib/platform'
import type * as Tauri from '@/lib/tauri'

// The real haptics wrapper runs: a Tauri shell on a touch device, the plugin's `impactFeedback` the spy.
const impact = vi.hoisted(() => vi.fn(async () => {}))
vi.mock('@tauri-apps/plugin-haptics', () => ({ impactFeedback: impact }))
vi.mock('@/lib/tauri', async (original) => ({ ...(await original<typeof Tauri>()), isTauri: () => true }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<typeof Platform>()), touch: () => true }))

import { Sidebar, SidebarProvider, useSidebar } from './sidebar'

const desktop = window.matchMedia
let seen: ReturnType<typeof useSidebar> | undefined
const Probe = () => ((seen = useSidebar()), null)
const roots: Array<() => Promise<void>> = []

beforeEach(() => {
  impact.mockClear()
})
afterEach(async () => {
  for (const unmount of roots.splice(0)) await unmount()
  document.body.innerHTML = ''
  window.matchMedia = desktop
})

const mount = async (el: ReactElement) => {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  roots.push(() => act(async () => root.unmount()))
  await act(async () => root.render(el))
}

const content = () =>
  h(
    'main',
    null,
    h('p', { id: 'plain' }, 'plain content'),
    h('div', { id: 'row', 'data-swipe': '' }, 'a session row'),
    h('div', { id: 'scroller', style: { overflowX: 'auto' } }, h('table', null, h('tbody', null, h('tr', null, h('td', { id: 'cell' }, 'wide'))))),
  )

/** A phone: every media query matches (`max-width`, `pointer: coarse`). The Sheet starts closed. */
const phone = async () => {
  window.matchMedia = ((q: string) => ({ ...desktop(q), matches: true })) as typeof window.matchMedia
  await mount(h(SidebarProvider, null, h(Sidebar, null, h('div', { id: 'nav' }, 'nav')), content(), h(Probe)))
  stubScroller()
}
/** A tablet: touch, but wider than a phone. The sidebar starts open. */
const tablet = async (defaultOpen: boolean) => {
  window.matchMedia = ((q: string) => ({ ...desktop(q), matches: q.includes('coarse') })) as typeof window.matchMedia
  await mount(h(SidebarProvider, { defaultOpen }, h(Sidebar, null, h('div', { id: 'nav' }, 'nav')), content(), h(Probe)))
  stubScroller()
}
/** jsdom has no layout: the table box is wider than its scroller. */
const stubScroller = () => {
  const s = document.getElementById('scroller')!
  Object.defineProperty(s, 'scrollWidth', { value: 900, configurable: true })
  Object.defineProperty(s, 'clientWidth', { value: 300, configurable: true })
}

type Pt = [x: number, y: number]
type End = 'touchend' | 'touchcancel'
/** A touch event as the browser delivers it: `touches` are the fingers still down, `changedTouches` the one that moved or lifted. */
const touchEvent = (type: string, points: Pt[]) => {
  const e = new Event(type, { bubbles: true })
  const list = points.map(([clientX, clientY]) => ({ clientX, clientY }))
  const lifted = type === 'touchend' || type === 'touchcancel'
  Object.defineProperties(e, { touches: { value: lifted ? [] : list }, changedTouches: { value: list.slice(0, 1) } })
  return e
}
/** One finger down at `from`, through the midpoint, up at `to`; `end` lets a test cancel instead of lifting. */
const drag = async (target: Element, from: Pt, to: Pt, end: End = 'touchend') => {
  await act(async () => {
    target.dispatchEvent(touchEvent('touchstart', [from]))
    target.dispatchEvent(touchEvent('touchmove', [[(from[0] + to[0]) / 2, (from[1] + to[1]) / 2]]))
    target.dispatchEvent(touchEvent('touchmove', [to]))
    target.dispatchEvent(touchEvent(end, [to]))
  })
  // The plugin loads lazily: let a pending haptic land before a test asserts that none fired.
  const settled = Promise.withResolvers<void>()
  setTimeout(settled.resolve, 10)
  await settled.promise
}
const el = (id: string) => document.getElementById(id)!
const RIGHT: [Pt, Pt] = [[150, 300], [270, 306]]
const LEFT: [Pt, Pt] = [[270, 300], [150, 306]]

describe('the sidebar swipe, on a phone', () => {
  test('a swipe right from mid-screen on plain content opens the Sheet, with one light haptic', async () => {
    await phone()
    expect(seen!.openMobile).toBe(false)
    await drag(el('plain'), ...RIGHT)
    expect(seen!.openMobile).toBe(true)
    expect(impact.mock.calls).toEqual([['light']])
  })

  test('a swipe left from the content or overlay beside the open Sheet closes it, with one light haptic', async () => {
    await phone()
    await drag(el('plain'), ...RIGHT)
    impact.mockClear()
    await drag(el('plain'), ...LEFT)
    expect(seen!.openMobile).toBe(false)
    expect(impact.mock.calls).toEqual([['light']])
  })

  test('a swipe left that starts on the open Sheet itself closes it', async () => {
    await phone()
    await drag(el('plain'), ...RIGHT)
    impact.mockClear()
    await drag(el('nav'), ...LEFT)
    expect(seen!.openMobile).toBe(false)
    expect(impact.mock.calls).toEqual([['light']])
  })

  test('a swipe that does not change the state (right on an open Sheet, left on a closed one) fires no haptic', async () => {
    await phone()
    await drag(el('plain'), ...LEFT)
    expect(seen!.openMobile).toBe(false)
    await drag(el('plain'), ...RIGHT)
    impact.mockClear()
    await drag(el('plain'), ...RIGHT)
    expect(seen!.openMobile).toBe(true)
    expect(impact).not.toHaveBeenCalled()
  })

  test('a mostly vertical drag scrolls: no change, no haptic (80 px down, 10 sideways; and a 3:2 diagonal)', async () => {
    await phone()
    await drag(el('plain'), [200, 300], [210, 380])
    await drag(el('plain'), [150, 300], [240, 360])
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
    await drag(el('plain'), ...RIGHT)
    impact.mockClear()
    await drag(el('plain'), [200, 300], [190, 380])
    expect(seen!.openMobile).toBe(true)
    expect(impact).not.toHaveBeenCalled()
  })

  test('a drag shorter than 64 px, slow or not far enough for a flick, does nothing', async () => {
    await phone()
    await drag(el('plain'), [200, 300], [232, 300])
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
  })

  test('a swipe that starts on a row with its own swipe, or inside a sideways scroller, is left to it', async () => {
    await phone()
    await drag(el('row'), ...RIGHT)
    await drag(el('cell'), ...RIGHT)
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
  })

  test('a cancelled touch (touchcancel) ends the gesture: no change, no haptic', async () => {
    await phone()
    await drag(el('plain'), ...RIGHT, 'touchcancel')
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
  })

  test('an active text selection leaves the drag to the selection', async () => {
    await phone()
    window.getSelection()!.selectAllChildren(el('plain'))
    await drag(el('plain'), ...RIGHT)
    window.getSelection()!.removeAllRanges()
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
  })

  test('two fingers (a pinch) are never a sidebar swipe', async () => {
    await phone()
    await act(async () => {
      el('plain').dispatchEvent(touchEvent('touchstart', [[150, 300], [200, 300]]))
      el('plain').dispatchEvent(touchEvent('touchmove', [[150, 300], [300, 300]]))
      el('plain').dispatchEvent(touchEvent('touchend', [[270, 306]]))
    })
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
  })

  test('a finger that lands second during a swipe cancels it', async () => {
    await phone()
    await act(async () => {
      el('plain').dispatchEvent(touchEvent('touchstart', [[150, 300]]))
      el('plain').dispatchEvent(touchEvent('touchmove', [[210, 303], [220, 400]]))
      el('plain').dispatchEvent(touchEvent('touchend', [[270, 306]]))
    })
    expect(seen!.openMobile).toBe(false)
    expect(impact).not.toHaveBeenCalled()
  })
})

describe('the sidebar swipe, on a tablet', () => {
  test('a swipe left from the content beside the open sidebar collapses it; a swipe right from mid-screen expands it; a haptic each', async () => {
    await tablet(true)
    expect(seen!.open).toBe(true)
    await drag(el('plain'), ...LEFT)
    expect(seen!.open).toBe(false)
    expect(impact.mock.calls).toEqual([['light']])
    await drag(el('plain'), ...RIGHT)
    expect(seen!.open).toBe(true)
    expect(impact.mock.calls).toEqual([['light'], ['light']])
  })

  test('right on an expanded sidebar, left on a collapsed one: nothing', async () => {
    await tablet(true)
    await drag(el('plain'), ...RIGHT)
    expect(seen!.open).toBe(true)
    await drag(el('row'), ...LEFT)
    expect(seen!.open).toBe(true)
    expect(impact).not.toHaveBeenCalled()
  })
})
