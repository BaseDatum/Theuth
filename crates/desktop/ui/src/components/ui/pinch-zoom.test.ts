import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, test, vi } from 'vitest'
import {
  clampOffset,
  clampScale,
  createPinchZoomController,
  DOUBLE_TAP_SCALE,
  IDENTITY_ZOOM,
  MAX_SCALE,
  MIN_SCALE,
  PinchZoom,
  toggleDoubleTap,
  zoomAtPoint,
  type ZoomRect,
} from './pinch-zoom'

const RECT: ZoomRect = { left: 0, top: 0, width: 400, height: 300 }

describe('PinchZoom math helpers', () => {
  test('clampScale enforces [1, 6] bounds and rejects non-finite values', () => {
    expect(clampScale(0.2)).toBe(MIN_SCALE)
    expect(clampScale(1)).toBe(1)
    expect(clampScale(3.5)).toBe(3.5)
    expect(clampScale(12)).toBe(MAX_SCALE)
    expect(clampScale(Number.NaN)).toBe(MIN_SCALE)
    expect(clampScale(Number.POSITIVE_INFINITY)).toBe(MIN_SCALE)
  })

  test('clampOffset zeroes pan at 1x and bounds pan to scaled extents', () => {
    expect(clampOffset(50, -40, 1, 400, 300)).toEqual({ x: 0, y: 0 })
    // At 2x on 400x300, maxX = 200, maxY = 150
    expect(clampOffset(500, -500, 2, 400, 300)).toEqual({ x: 200, y: -150 })
    expect(clampOffset(40, -30, 2, 400, 300)).toEqual({ x: 40, y: -30 })
  })

  test('zoomAtPoint keeps focal point stationary and resets to origin at 1x', () => {
    // Focal point at (300, 150) on 400x300 -> (cx=100, cy=0); 1x -> 2x shifts x to -100
    const zoomed = zoomAtPoint(IDENTITY_ZOOM, 2, 300, 150, 400, 300)
    expect(zoomed).toEqual({ scale: 2, x: -100, y: 0 })
    expect(zoomAtPoint(zoomed, 0.5, 300, 150, 400, 300)).toEqual({ scale: 1, x: 0, y: 0 })
  })

  test('toggleDoubleTap alternates 1x <-> 2x', () => {
    const z1 = toggleDoubleTap(IDENTITY_ZOOM, 200, 150, 400, 300)
    expect(z1.scale).toBe(DOUBLE_TAP_SCALE)
    const z2 = toggleDoubleTap(z1, 200, 150, 400, 300)
    expect(z2).toEqual({ scale: 1, x: 0, y: 0 })
    // Also resets from any arbitrary zoomed scale (> 1x) back to 1x
    const z3 = toggleDoubleTap({ scale: 4.5, x: 30, y: -20 }, 200, 150, 400, 300)
    expect(z3).toEqual({ scale: 1, x: 0, y: 0 })
  })
})

describe('createPinchZoomController', () => {
  test('two-finger pointer pinch scales, clamps to [1, 6], and one-finger pans when zoomed', () => {
    const onChange = vi.fn()
    const ctrl = createPinchZoomController({ onChange })

    // Place two fingers 100px apart centered at (200, 150)
    ctrl.pointerDown(1, 150, 150, 100, RECT)
    const second = ctrl.pointerDown(2, 250, 150, 105, RECT)
    expect(second.shouldCapture).toBe(true)

    // Spread to 300px apart -> 3x scale
    ctrl.pointerMove(1, 50, 150, RECT)
    ctrl.pointerMove(2, 350, 150, RECT)
    expect(ctrl.getState().scale).toBeCloseTo(3, 5)

    // Spread huge -> clamped to MAX_SCALE (6)
    ctrl.pointerMove(1, -1000, 150, RECT)
    ctrl.pointerMove(2, 1400, 150, RECT)
    expect(ctrl.getState().scale).toBe(MAX_SCALE)

    // Lift one finger, pan with remaining finger
    ctrl.pointerUp(2)
    const beforePan = ctrl.getState()
    ctrl.pointerMove(1, -950, 170, RECT)
    expect(ctrl.getState().x).toBe(beforePan.x + 50)
    expect(ctrl.getState().y).toBe(beforePan.y + 20)

    // Pinch back together -> clamped to MIN_SCALE (1) and pan resets to (0, 0)
    ctrl.pointerDown(3, -1050, 170, 200, RECT)
    ctrl.pointerMove(3, -951, 170, RECT)
    expect(ctrl.getState().scale).toBe(MIN_SCALE)
    expect(ctrl.getState().x).toBe(0)
    expect(ctrl.getState().y).toBe(0)
    expect(onChange).toHaveBeenCalled()
  })

  test('double-tap toggles 1x -> 2x -> 1x and ignores slow or distant taps', () => {
    const ctrl = createPinchZoomController()

    // First tap
    expect(ctrl.pointerDown(1, 200, 150, 1000, RECT).toggled).toBe(false)
    ctrl.pointerUp(1)
    // Second tap within 320ms & 28px -> 2x
    expect(ctrl.pointerDown(2, 205, 152, 1150, RECT).toggled).toBe(true)
    ctrl.pointerUp(2)
    expect(ctrl.getState().scale).toBe(2)

    // Slow tap (> 320ms later) does not toggle
    expect(ctrl.pointerDown(3, 200, 150, 2000, RECT).toggled).toBe(false)
    ctrl.pointerUp(3)
    expect(ctrl.getState().scale).toBe(2)

    // Quick follow-up tap toggles back to 1x
    expect(ctrl.pointerDown(4, 202, 150, 2150, RECT).toggled).toBe(true)
    ctrl.pointerUp(4)
    expect(ctrl.getState()).toEqual({ scale: 1, x: 0, y: 0 })

    // Distant tap (> 28px) does not toggle
    ctrl.pointerDown(5, 50, 50, 3000, RECT)
    ctrl.pointerUp(5)
    expect(ctrl.pointerDown(6, 200, 50, 3100, RECT).toggled).toBe(false)
    expect(ctrl.getState().scale).toBe(1)
  })

  test('Safari gesture* events zoom smoothly and yield when two touch pointers are active', () => {
    const ctrl = createPinchZoomController()

    // Trackpad/Safari gesture with 0 touch pointers
    ctrl.gestureStart()
    ctrl.gestureChange(2.5, 200, 150, RECT)
    expect(ctrl.getState().scale).toBeCloseTo(2.5, 5)
    ctrl.gestureChange(10, 200, 150, RECT)
    expect(ctrl.getState().scale).toBe(MAX_SCALE)
    ctrl.gestureEnd()

    // With 2 active touch pointers, gestureChange must not double-scale
    ctrl.reset()
    ctrl.pointerDown(1, 150, 150, 100, RECT)
    ctrl.pointerDown(2, 250, 150, 105, RECT)
    ctrl.gestureStart()
    ctrl.gestureChange(3, 200, 150, RECT)
    expect(ctrl.getState().scale).toBe(1)
  })

  test('ctrl+wheel zooms on desktop; plain wheel passes through at 1x and pans when zoomed', () => {
    const ctrl = createPinchZoomController()

    // Plain wheel at 1x does not hijack scrolling
    expect(ctrl.wheel(50, 0, 0, false, 200, 150, RECT)).toBe(false)
    expect(ctrl.getState().scale).toBe(1)

    // ctrl+wheel zooms in
    expect(ctrl.wheel(-100, 0, 0, true, 200, 150, RECT)).toBe(true)
    expect(ctrl.getState().scale).toBeGreaterThan(2)

    // Plain wheel while zoomed pans
    expect(ctrl.wheel(20, 30, 0, false, 200, 150, RECT)).toBe(true)
    expect(ctrl.getState().x).toBe(-30)
    expect(ctrl.getState().y).toBe(-20)

    // Massive ctrl+wheel zooms out to 1x minimum
    expect(ctrl.wheel(5000, 0, 0, true, 200, 150, RECT)).toBe(true)
    expect(ctrl.getState()).toEqual({ scale: 1, x: 0, y: 0 })
  })

  test('reset restores identity zoom and clears pointers/gestures', () => {
    const ctrl = createPinchZoomController()
    ctrl.pointerDown(1, 200, 150, 100, RECT)
    ctrl.pointerDown(2, 300, 150, 110, RECT)
    ctrl.pointerMove(2, 500, 150, RECT)
    expect(ctrl.getState().scale).toBeGreaterThan(1)

    ctrl.reset()
    expect(ctrl.getState()).toEqual({ scale: 1, x: 0, y: 0 })
    expect(ctrl.pointerCount()).toBe(0)
  })
})

const origUA = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')
const origTouchPoints = Object.getOwnPropertyDescriptor(Navigator.prototype, 'maxTouchPoints')

function setEnv(ua: string, maxTouchPoints: number, tauri: boolean) {
  Object.defineProperty(navigator, 'userAgent', { configurable: true, value: ua })
  Object.defineProperty(navigator, 'maxTouchPoints', { configurable: true, value: maxTouchPoints })
  if (tauri) {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
  } else {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  }
}

describe('PinchZoom component', () => {
  afterEach(() => {
    document.body.innerHTML = ''
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    if (origUA) Object.defineProperty(Navigator.prototype, 'userAgent', origUA)
    if (origTouchPoints) Object.defineProperty(Navigator.prototype, 'maxTouchPoints', origTouchPoints)
  })

  test('is inert on desktop (macOS, Windows, Linux, plain web): renders child directly with no wrapper or listeners', async () => {
    const desktopEnvs = [
      { tauri: true, ua: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', touch: 0 },
      { tauri: true, ua: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)', touch: 10 },
      { tauri: true, ua: 'Mozilla/5.0 (X11; Linux x86_64)', touch: 0 },
      { tauri: false, ua: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', touch: 0 },
    ]
    for (const env of desktopEnvs) {
      setEnv(env.ua, env.touch, env.tauri)
      const child = createElement('img', { src: 'shot.png', alt: 'Shot' })
      const html = renderToStaticMarkup(createElement(PinchZoom, { resetKey: 'img-1', className: 'extra' }, child))
      expect(html).toBe(renderToStaticMarkup(child))

      // Mount in DOM and verify no gesture/wheel/touch listeners are attached
      const host = document.body.appendChild(document.createElement('div'))
      const root = createRoot(host)
      // Spy after createRoot(host) so React's own root-delegation listeners are excluded.
      const addSpy = vi.spyOn(HTMLElement.prototype, 'addEventListener')
      await act(async () => {
        root.render(createElement(PinchZoom, { resetKey: 'img-1', className: 'extra' }, createElement('img', { src: 'shot.png', alt: 'Shot' })))
      })
      expect(host.children).toHaveLength(1)
      expect(host.firstElementChild?.tagName).toBe('IMG')
      expect(host.querySelector('[data-pinch-zoom]')).toBeNull()
      const registeredTypes = addSpy.mock.calls.map(([type]) => type)
      for (const ev of ['wheel', 'touchmove', 'gesturestart', 'gesturechange', 'gestureend', 'pointerdown', 'pointermove', 'pointerup']) {
        expect(registeredTypes).not.toContain(ev)
      }
      addSpy.mockRestore()
      await act(async () => root.unmount())
      host.remove()
    }
  })

  test('is active on iOS/iPadOS: renders data-pinch-zoom wrapper and attaches gesture listeners', async () => {
    const iosEnvs = [
      { tauri: true, ua: 'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)', touch: 5 },
      { tauri: true, ua: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', touch: 5 },
      { tauri: false, ua: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)', touch: 5 },
    ]
    for (const env of iosEnvs) {
      setEnv(env.ua, env.touch, env.tauri)
      const html = renderToStaticMarkup(
        createElement(PinchZoom, { resetKey: 'img-1' }, createElement('img', { src: 'shot.png', alt: 'Shot' })),
      )
      expect(html).toContain('data-pinch-zoom=""')
      expect(html).toContain('data-scale="1.00"')
      expect(html).toContain('src="shot.png"')

      const host = document.body.appendChild(document.createElement('div'))
      const root = createRoot(host)
      const addSpy = vi.spyOn(HTMLElement.prototype, 'addEventListener')
      await act(async () => {
        root.render(createElement(PinchZoom, { resetKey: 'img-1' }, createElement('img', { src: 'shot.png', alt: 'Shot' })))
      })
      expect(host.querySelector('[data-pinch-zoom=""]')).not.toBeNull()
      const registeredTypes = addSpy.mock.calls.map(([type]) => type)
      expect(registeredTypes).toContain('wheel')
      expect(registeredTypes).toContain('touchmove')
      expect(registeredTypes).toContain('gesturestart')
      expect(registeredTypes).toContain('gesturechange')
      expect(registeredTypes).toContain('gestureend')
      addSpy.mockRestore()
      await act(async () => root.unmount())
      host.remove()
    }
  })
})
