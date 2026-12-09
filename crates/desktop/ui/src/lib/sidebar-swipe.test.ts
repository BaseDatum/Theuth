import '../components/settings/test-dom'
import { afterEach, describe, expect, test } from 'vitest'
import {
  AXIS_LOCK_PX,
  beginSwipe,
  COMMIT_PX,
  finishSwipe,
  hasTextSelection,
  lockAxis,
  noSidebarSwipe,
  swipeOwnsTarget,
  trackSwipe,
} from './sidebar-swipe'

/** A finger from (0,0) to (dx,dy) in `ms`, moving through the midpoint like a real drag; the intent the release gives. */
const swipe = (dx: number, dy: number, ms: number, open: boolean) => {
  const g = beginSwipe(200, 300, 0)
  trackSwipe(g, 200 + dx / 2, 300 + dy / 2)
  trackSwipe(g, 200 + dx, 300 + dy)
  return finishSwipe(g, 200 + dx, 300 + dy, ms, open)
}

describe('axis lock', () => {
  test('free inside 12 px; past it x only when mostly horizontal (|dx| ≥ 2|dy|), else y', () => {
    expect(AXIS_LOCK_PX).toBe(12)
    expect(lockAxis(12, 0)).toBeNull()
    expect(lockAxis(-8, 12)).toBeNull()
    expect(lockAxis(14, 3)).toBe('x')
    expect(lockAxis(-30, 15)).toBe('x')
    expect(lockAxis(30, 16)).toBe('y')
    expect(lockAxis(10, -30)).toBe('y')
  })

  test('the lock sticks: a gesture that started vertical never turns into a swipe', () => {
    const g = beginSwipe(200, 300, 0)
    expect(trackSwipe(g, 202, 320)).toBe('y')
    expect(finishSwipe(g, 320, 322, 100, false)).toBeNull()
  })
})

describe('what a release means', () => {
  test('a swipe right from mid-screen opens a closed sidebar; a swipe left closes an open one', () => {
    expect(swipe(120, 8, 300, false)).toBe('open')
    expect(swipe(-120, -8, 300, true)).toBe('close')
  })

  test('the wrong way for the state does nothing: right on an open sidebar, left on a closed one', () => {
    expect(swipe(120, 0, 300, true)).toBeNull()
    expect(swipe(-120, 0, 300, false)).toBeNull()
  })

  test('a mostly vertical drag (80 px down, 10 px sideways) never opens or closes', () => {
    expect(swipe(10, 80, 300, false)).toBeNull()
    expect(swipe(-10, 80, 300, true)).toBeNull()
  })

  test('a 3:2 diagonal is a scroll, not a swipe', () => {
    expect(swipe(90, 60, 300, false)).toBeNull()
    expect(swipe(-90, 60, 300, true)).toBeNull()
  })

  test('a drag that starts flat but curves past 2:1 by the release is not a swipe', () => {
    const g = beginSwipe(200, 300, 0)
    expect(trackSwipe(g, 216, 302)).toBe('x')
    expect(finishSwipe(g, 290, 400, 300, false)).toBeNull()
  })

  test('commits only past 64 px when slow; at or under it nothing', () => {
    expect(COMMIT_PX).toBe(64)
    expect(swipe(64, 0, 600, false)).toBeNull()
    expect(swipe(65, 0, 600, false)).toBe('open')
    expect(swipe(-64, 0, 600, true)).toBeNull()
    expect(swipe(-65, 0, 600, true)).toBe('close')
  })

  test('a fast flick commits early: over 40 px at over 0.5 px/ms; slow, or 40 px flat, does not', () => {
    expect(swipe(50, 0, 40, false)).toBe('open')
    expect(swipe(-50, 0, 40, true)).toBe('close')
    expect(swipe(50, 0, 200, false)).toBeNull()
    expect(swipe(40, 0, 10, false)).toBeNull()
    expect(swipe(30, 0, 5, false)).toBeNull()
  })
})

describe('swipeOwnsTarget', () => {
  afterEach(() => {
    document.body.innerHTML = ''
    window.getSelection()?.removeAllRanges()
  })
  const put = (html: string) => {
    document.body.innerHTML = html
    return document.body.firstElementChild!
  }
  /** jsdom has no layout: give an element a scroll width. */
  const sizes = (el: Element, scrollWidth: number, clientWidth: number) => {
    Object.defineProperty(el, 'scrollWidth', { value: scrollWidth, configurable: true })
    Object.defineProperty(el, 'clientWidth', { value: clientWidth, configurable: true })
  }

  test('a plain div, and nothing at all, are not owned', () => {
    expect(swipeOwnsTarget(put('<div><p id="t">text</p></div>').querySelector('#t'))).toBe(false)
    expect(swipeOwnsTarget(null)).toBe(false)
  })

  test('a row with its own swipe (data-swipe), and anything inside it', () => {
    const row = put('<div data-swipe=""><span id="t">session</span></div>')
    expect(swipeOwnsTarget(row)).toBe(true)
    expect(swipeOwnsTarget(row.querySelector('#t'))).toBe(true)
  })

  test('the opt-out attribute, spread from noSidebarSwipe, and anything inside it', () => {
    const [attr] = Object.keys(noSidebarSwipe)
    const el = put(`<div ${attr}=""><i id="t"></i></div>`)
    expect(attr).toBe('data-no-sidebar-swipe')
    expect(swipeOwnsTarget(el.querySelector('#t'))).toBe(true)
  })

  test('a horizontal scroller that really scrolls (overflow-x auto|scroll, wider content), from any descendant', () => {
    for (const overflow of ['auto', 'scroll']) {
      const box = put(`<div style="overflow-x:${overflow}"><table><tr><td id="t">wide</td></tr></table></div>`)
      sizes(box, 800, 300)
      expect(swipeOwnsTarget(box.querySelector('#t'))).toBe(true)
    }
  })

  test('a scroller that fits, or one that only scrolls vertically, is not owned', () => {
    const fits = put('<div style="overflow-x:auto"><p id="t">short</p></div>')
    sizes(fits, 300, 300)
    expect(swipeOwnsTarget(fits.querySelector('#t'))).toBe(false)
    const tall = put('<div style="overflow-y:auto"><p id="t">tall</p></div>')
    sizes(tall, 800, 300)
    expect(swipeOwnsTarget(tall.querySelector('#t'))).toBe(false)
    const hidden = put('<div style="overflow-x:hidden"><p id="t">clipped</p></div>')
    sizes(hidden, 800, 300)
    expect(swipeOwnsTarget(hidden.querySelector('#t'))).toBe(false)
  })

  test('sliders, inputs, textareas, selects, contenteditable (but not contenteditable=false)', () => {
    for (const html of [
      '<input type="range">',
      '<input type="text">',
      '<textarea></textarea>',
      '<select><option>a</option></select>',
      '<div role="slider" tabindex="0"></div>',
      '<div contenteditable="true"><p id="t">typing</p></div>',
      '<div contenteditable=""><p id="t">typing</p></div>',
    ]) {
      const el = put(html)
      expect(swipeOwnsTarget(el.querySelector('#t') ?? el), html).toBe(true)
    }
    expect(swipeOwnsTarget(put('<div contenteditable="false"><p id="t">locked</p></div>').querySelector('#t'))).toBe(false)
  })

  test('canvas, media, code blocks, graph surfaces and separators (resize handles)', () => {
    for (const html of [
      '<canvas></canvas>',
      '<video></video>',
      '<audio></audio>',
      '<pre><code id="t">code</code></pre>',
      '<div class="react-flow"><div id="t" class="react-flow__node"></div></div>',
      '<div class="leaflet-container"><div id="t"></div></div>',
      '<div role="separator"></div>',
    ]) {
      const el = put(html)
      expect(swipeOwnsTarget(el.querySelector('#t') ?? el), html).toBe(true)
    }
  })

  test('hasTextSelection: only a non-collapsed selection', () => {
    const p = put('<p>some selectable text</p>')
    expect(hasTextSelection()).toBe(false)
    window.getSelection()!.selectAllChildren(p)
    expect(hasTextSelection()).toBe(true)
    window.getSelection()!.collapseToStart()
    expect(hasTextSelection()).toBe(false)
  })
})
