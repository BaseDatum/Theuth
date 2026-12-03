import '@/lib/panes.testing'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { computeChipRowOverflow, OVERFLOW_EPSILON, ScrollableChipRow } from './ScrollableChipRow'

let unmount = async () => {}

afterEach(async () => {
  await unmount()
})

describe('computeChipRowOverflow', () => {
  test('hides both indicators when all chips fit or layout is 0px (jsdom)', () => {
    expect(computeChipRowOverflow({ scrollLeft: 0, clientWidth: 0, scrollWidth: 0 })).toEqual({
      canScrollLeft: false,
      canScrollRight: false,
      scrollStep: 0,
    })
    expect(computeChipRowOverflow({ scrollLeft: 0, clientWidth: 500, scrollWidth: 480 })).toEqual({
      canScrollLeft: false,
      canScrollRight: false,
      scrollStep: 0,
    })
    expect(
      computeChipRowOverflow({ scrollLeft: 0, clientWidth: 500, scrollWidth: 500 + OVERFLOW_EPSILON }),
    ).toEqual({
      canScrollLeft: false,
      canScrollRight: false,
      scrollStep: 0,
    })
  })

  test('shows only right indicator at start of an overflowing strip and computes ~80% step', () => {
    expect(computeChipRowOverflow({ scrollLeft: 0, clientWidth: 400, scrollWidth: 960 })).toEqual({
      canScrollLeft: false,
      canScrollRight: true,
      scrollStep: 320,
    })
    // Sub-pixel jitter within epsilon at start still keeps left hidden.
    expect(computeChipRowOverflow({ scrollLeft: OVERFLOW_EPSILON, clientWidth: 400, scrollWidth: 960 })).toEqual({
      canScrollLeft: false,
      canScrollRight: true,
      scrollStep: 320,
    })
  })

  test('shows both indicators when scrolled into the middle', () => {
    expect(computeChipRowOverflow({ scrollLeft: 200, clientWidth: 400, scrollWidth: 960 })).toEqual({
      canScrollLeft: true,
      canScrollRight: true,
      scrollStep: 320,
    })
  })

  test('shows only left indicator when scrolled to the right edge (within epsilon)', () => {
    expect(computeChipRowOverflow({ scrollLeft: 560, clientWidth: 400, scrollWidth: 960 })).toEqual({
      canScrollLeft: true,
      canScrollRight: false,
      scrollStep: 320,
    })
    expect(
      computeChipRowOverflow({ scrollLeft: 560 - OVERFLOW_EPSILON, clientWidth: 400, scrollWidth: 960 }),
    ).toEqual({
      canScrollLeft: true,
      canScrollRight: false,
      scrollStep: 320,
    })
  })

  test('handles narrow split panes and clamps out-of-range scrollLeft values', () => {
    expect(computeChipRowOverflow({ scrollLeft: -10, clientWidth: 120, scrollWidth: 600 })).toEqual({
      canScrollLeft: false,
      canScrollRight: true,
      scrollStep: 96,
    })
    expect(computeChipRowOverflow({ scrollLeft: 999, clientWidth: 120, scrollWidth: 600 })).toEqual({
      canScrollLeft: true,
      canScrollRight: false,
      scrollStep: 96,
    })
  })
})

describe('ScrollableChipRow DOM interactions', () => {
  test('toggles left/right chevron buttons on scroll and clicks scroll by ~80% width smoothly', async () => {
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }

    await act(async () => {
      root.render(
        h(ScrollableChipRow, {
          'aria-label': 'Filter by item type',
          dataAttr: 'data-library-type-chips',
          children: [
            h('button', { key: 'all', type: 'button' }, 'All'),
            h('button', { key: 'art', type: 'button' }, 'Artifacts'),
            h('button', { key: 'kn', type: 'button' }, 'Knowledge'),
          ],
        }),
      )
    })

    const track = host.querySelector<HTMLDivElement>('[data-library-type-chips]')!
    expect(track).not.toBeNull()
    // Without layout (0px), indicators stay hidden.
    expect(host.querySelector('[data-chip-scroll="left"]')).toBeNull()
    expect(host.querySelector('[data-chip-scroll="right"]')).toBeNull()

    // Simulate overflowing layout metrics + smooth scrollBy spy.
    let scrollLeft = 0
    Object.defineProperty(track, 'clientWidth', { configurable: true, get: () => 300 })
    Object.defineProperty(track, 'scrollWidth', { configurable: true, get: () => 900 })
    Object.defineProperty(track, 'scrollLeft', {
      configurable: true,
      get: () => scrollLeft,
      set: (v: number) => {
        scrollLeft = v
      },
    })
    const scrollBySpy = vi.fn(({ left }: { left?: number; behavior?: ScrollBehavior }) => {
      scrollLeft = Math.max(0, Math.min(600, scrollLeft + (left ?? 0)))
      track.dispatchEvent(new Event('scroll'))
    })
    track.scrollBy = scrollBySpy as unknown as typeof track.scrollBy

    // Trigger scroll event to pick up simulated overflow at scrollLeft = 0.
    await act(async () => {
      track.dispatchEvent(new Event('scroll'))
    })
    expect(host.querySelector('[data-chip-scroll="left"]')).toBeNull()
    const rightBtn = host.querySelector<HTMLButtonElement>('[data-chip-scroll="right"]')
    expect(rightBtn).not.toBeNull()

    // Clicking right chevron scrolls smoothly by 80% of 300px = 240px and reveals left chevron.
    await act(async () => {
      rightBtn!.click()
    })
    expect(scrollBySpy).toHaveBeenCalledWith({ left: 240, behavior: 'smooth' })
    expect(scrollLeft).toBe(240)
    expect(host.querySelector('[data-chip-scroll="left"]')).not.toBeNull()
    expect(host.querySelector('[data-chip-scroll="right"]')).not.toBeNull()

    // Shift+wheel scrolls horizontally.
    await act(async () => {
      track.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, deltaX: 0, shiftKey: true, bubbles: true, cancelable: true }))
      track.dispatchEvent(new Event('scroll'))
    })
    expect(scrollLeft).toBe(360)

    // Scroll all the way to the right edge -> right chevron disappears, left remains.
    await act(async () => {
      scrollLeft = 600
      track.dispatchEvent(new Event('scroll'))
    })
    expect(host.querySelector('[data-chip-scroll="left"]')).not.toBeNull()
    expect(host.querySelector('[data-chip-scroll="right"]')).toBeNull()

    // Clicking left chevron scrolls smoothly left by -240px.
    const leftBtn = host.querySelector<HTMLButtonElement>('[data-chip-scroll="left"]')!
    await act(async () => {
      leftBtn.click()
    })
    expect(scrollBySpy).toHaveBeenLastCalledWith({ left: -240, behavior: 'smooth' })
    expect(scrollLeft).toBe(360)
  })
})
