import { readFileSync } from 'node:fs'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { installIosZoomGuard, isInsideZoomable, isIosDevice } from './ios-zoom-guard'

type Listener = (e: Event) => void

function makeTarget() {
  const listeners = new Map<string, Set<Listener>>()
  const target: EventTarget = {
    addEventListener(type: string, cb: EventListenerOrEventListenerObject | null) {
      if (typeof cb !== 'function') return
      let set = listeners.get(type)
      if (!set) {
        set = new Set()
        listeners.set(type, set)
      }
      set.add(cb)
    },
    removeEventListener(type: string, cb: EventListenerOrEventListenerObject | null) {
      if (typeof cb !== 'function') return
      listeners.get(type)?.delete(cb)
    },
    dispatchEvent(event: Event) {
      for (const cb of listeners.get(event.type) ?? []) cb(event)
      return !event.defaultPrevented
    },
  }
  const fire = (type: string, eventTarget: unknown, extra?: Record<string, unknown>) => {
    let prevented = false
    const ev = {
      type,
      target: eventTarget,
      get defaultPrevented() {
        return prevented
      },
      preventDefault() {
        prevented = true
      },
      ...extra,
    } as unknown as Event
    target.dispatchEvent(ev)
    return prevented
  }
  return { target, listeners, fire }
}

const mockEl = (insideZoomable: boolean) => ({
  closest: (sel: string) => (insideZoomable && sel === '[data-pinch-zoom]' ? {} : null),
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('isIosDevice', () => {
  test('true for iPhone, iPad, iPadOS (Macintosh + multi-touch), and Tauri iOS', () => {
    vi.stubGlobal('window', {})
    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)', maxTouchPoints: 5 })
    expect(isIosDevice()).toBe(true)

    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)', maxTouchPoints: 5 })
    expect(isIosDevice()).toBe(true)

    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 5 })
    expect(isIosDevice()).toBe(true)
  })

  test('false for macOS desktop, Windows, and Linux', () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: {} })
    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 0 })
    expect(isIosDevice()).toBe(false)

    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)', maxTouchPoints: 10 })
    expect(isIosDevice()).toBe(false)

    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', maxTouchPoints: 0 })
    expect(isIosDevice()).toBe(false)
  })
})

describe('isInsideZoomable', () => {
  test('matches elements and text nodes inside [data-pinch-zoom]', () => {
    expect(isInsideZoomable(null)).toBe(false)
    expect(isInsideZoomable(mockEl(false) as unknown as EventTarget)).toBe(false)
    expect(isInsideZoomable(mockEl(true) as unknown as EventTarget)).toBe(true)
    // Text node target whose parentElement is inside [data-pinch-zoom]
    expect(isInsideZoomable({ parentElement: mockEl(true) } as unknown as EventTarget)).toBe(true)
    expect(isInsideZoomable({ parentElement: mockEl(false) } as unknown as EventTarget)).toBe(false)
  })
})

describe('installIosZoomGuard', () => {
  test('blocks gesturestart/gesturechange/gestureend outside [data-pinch-zoom] and allows them inside', () => {
    const { target, fire } = makeTarget()
    const stop = installIosZoomGuard({ target, force: true })

    for (const type of ['gesturestart', 'gesturechange', 'gestureend']) {
      expect(fire(type, mockEl(false))).toBe(true)
      expect(fire(type, mockEl(true))).toBe(false)
      expect(fire(type, { parentElement: mockEl(true) })).toBe(false)
    }

    stop()
    expect(fire('gesturestart', mockEl(false))).toBe(false)
  })

  test('blocks multi-touch touchmove outside [data-pinch-zoom], allows inside, never blocks single-finger scroll', () => {
    const { target, fire } = makeTarget()
    const stop = installIosZoomGuard({ target, force: true })

    expect(fire('touchmove', mockEl(false), { touches: [{}, {}] })).toBe(true)
    expect(fire('touchmove', mockEl(true), { touches: [{}, {}] })).toBe(false)
    expect(fire('touchmove', mockEl(false), { touches: [{}] })).toBe(false)

    stop()
  })

  test('is a no-op on desktop (macOS, Windows, Linux, plain web) and leaves document untouched', () => {
    const desktopEnvs = [
      { win: { __TAURI_INTERNALS__: {} }, ua: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', touch: 0 },
      { win: { __TAURI_INTERNALS__: {} }, ua: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)', touch: 10 },
      { win: { __TAURI_INTERNALS__: {} }, ua: 'Mozilla/5.0 (X11; Linux x86_64)', touch: 0 },
      { win: {}, ua: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', touch: 0 },
    ]
    for (const env of desktopEnvs) {
      vi.stubGlobal('window', env.win)
      vi.stubGlobal('navigator', { userAgent: env.ua, maxTouchPoints: env.touch })
      const { target, listeners, fire } = makeTarget()
      const fakeDoc = Object.assign(target, { documentElement: { dataset: {} as Record<string, string> } })
      vi.stubGlobal('document', fakeDoc)
      const stop = installIosZoomGuard()
      expect(listeners.size).toBe(0)
      expect('iosZoomGuard' in fakeDoc.documentElement.dataset).toBe(false)
      expect(fire('gesturestart', mockEl(false))).toBe(false)
      stop()
    }
  })

  test('marks documentElement with data-ios-zoom-guard on iOS and cleans up on dispose', () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: {} })
    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)', maxTouchPoints: 5 })
    const { target, listeners } = makeTarget()
    const fakeDoc = Object.assign(target, { documentElement: { dataset: {} as Record<string, string> } })
    vi.stubGlobal('document', fakeDoc)
    const stop = installIosZoomGuard()
    expect(listeners.size).toBe(4)
    expect(fakeDoc.documentElement.dataset.iosZoomGuard).toBe('')
    stop()
    expect('iosZoomGuard' in fakeDoc.documentElement.dataset).toBe(false)
  })

  test('index.html locks viewport scale while preserving viewport-fit and styles.css scopes touch-action: none to iOS', () => {
    const html = readFileSync(new URL('../../index.html', import.meta.url), 'utf8')
    const meta = html.match(/<meta\s+name="viewport"\s+content="([^"]+)"/)?.[1] ?? ''
    expect(meta).toContain('width=device-width')
    expect(meta).toContain('initial-scale=1')
    expect(meta).toContain('maximum-scale=1')
    expect(meta).toContain('user-scalable=no')
    expect(meta).toContain('viewport-fit=cover')

    const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8')
    expect(css).toContain('touch-action: manipulation;')
    expect(css).toMatch(/html\[data-container="ios"\]\s+\[data-pinch-zoom\][^}]*touch-action:\s*none/)
    expect(css).toMatch(/html\[data-ios-zoom-guard\]\s+\[data-pinch-zoom\][^}]*touch-action:\s*none/)
    // Must not apply an unscoped [data-pinch-zoom] touch-action: none rule on desktop.
    expect(css).not.toMatch(/^\s*\[data-pinch-zoom\]/m)
  })
})
