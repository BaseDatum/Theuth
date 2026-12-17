// Mounted DOM regression tests for `WindowViewer` (240 contract review fixes #2, #4, #6, #13):
// - #2: `<canvas>` sized `h-full w-full object-contain`, mapping pointer events against canvas rect & ignoring gutter clicks
// - #4: desktop multi-click count tracking when `PointerEvent.detail === 0`
// - #6: `control_mode` / `focus` sent over open binary channel first; server-resolved `window_id` carried for RPC fallbacks
// - #13: non-passive `wheel` listener attached via `useEffect` (`{ passive: false }`) and cleaned up on unmount

import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { RpcClient } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { WindowViewer } from './WindowViewer'
import {
  type ClientControlMsg,
  ERROR_CODE_SESSION_LOCKED,
  FrameType,
  type WindowOpenReply,
  decodeWindowFrame,
  encodeWindowFrame,
} from './wire'

class FakeWebSocket {
  static instances: FakeWebSocket[] = []
  static last: FakeWebSocket | null = null

  readyState = 0
  binaryType: BinaryType = 'arraybuffer'
  onopen: ((ev: Event) => void) | null = null
  onmessage: ((ev: MessageEvent) => void) | null = null
  onerror: ((ev: Event) => void) | null = null
  onclose: ((ev: CloseEvent) => void) | null = null
  sent: Uint8Array[] = []

  constructor(readonly url: string) {
    FakeWebSocket.instances.push(this)
    FakeWebSocket.last = this
  }

  open() {
    this.readyState = 1
    this.onopen?.(new Event('open'))
  }

  send(data: ArrayBuffer | ArrayBufferView | string) {
    if (data instanceof ArrayBuffer) {
      this.sent.push(new Uint8Array(data.slice(0)))
    } else if (ArrayBuffer.isView(data)) {
      this.sent.push(new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength)))
    }
  }

  close() {
    this.readyState = 3
  }

  decodedControlMsgs(): ClientControlMsg[] {
    const dec = new TextDecoder()
    return this.sent.map((buf) => {
      const frame = decodeWindowFrame(buf)
      expect(frame.header.frameType).toBe(FrameType.ClientControl)
      return JSON.parse(dec.decode(frame.payload)) as ClientControlMsg
    })
  }
}

function makeOpenReply(overrides: Partial<WindowOpenReply> = {}): WindowOpenReply {
  return {
    stream_id: 'stream-1',
    window_id: 'w-42',
    ws_url: 'ws://127.0.0.1:43210/window/stream-1?grant=testgrant',
    codec: 'jpeg',
    width_px: 500,
    height_px: 500,
    logical_w: 500,
    logical_h: 500,
    scale: 1,
    title: 'Editor',
    app: 'TextEdit',
    interactive: true,
    control_mode: 'pid',
    degraded_inplace: false,
    capabilities: {
      background_input: true,
      resize: true,
      virtual_display: true,
      take_control: true,
      encoder: 'videotoolbox',
      platform: 'macos',
    },
    driver_host: 'desktop',
    ...overrides,
  }
}

function createFakeClient(reply: WindowOpenReply) {
  const calls: Array<{ method: string; params: unknown[] }> = []
  const call = vi.fn(async (method: string, params: unknown[] = []) => {
    calls.push({ method, params })
    if (method === 'window_open') return reply
    if (method === 'window_list') return []
    if (method === 'window_control_mode') {
      return {
        mode: params[1],
        degraded_inplace: reply.degraded_inplace,
        capabilities: reply.capabilities,
      }
    }
    return undefined
  })
  const client = {
    loopback: true,
    linkEngine: null,
    call,
  } as unknown as RpcClient
  return { client, call, calls }
}

function dispatchPointer(
  target: EventTarget,
  type: 'pointerdown' | 'pointerup' | 'pointermove' | 'pointerenter' | 'pointerleave' | 'pointercancel',
  init: { clientX: number; clientY: number; button?: number; detail?: number; pointerType?: string },
) {
  const ev = new MouseEvent(type, {
    bubbles: true,
    cancelable: true,
    clientX: init.clientX,
    clientY: init.clientY,
    button: init.button ?? 0,
    detail: init.detail ?? 0,
  })
  Object.defineProperty(ev, 'pointerType', { value: init.pointerType ?? 'mouse' })
  target.dispatchEvent(ev)
  return ev
}

let container: HTMLDivElement | null = null
let root: Root | null = null
let rafQueue: FrameRequestCallback[] = []

beforeEach(() => {
  FakeWebSocket.instances = []
  FakeWebSocket.last = null
  rafQueue = []
  vi.stubGlobal('WebSocket', FakeWebSocket)
  vi.stubGlobal('isSecureContext', false)
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    rafQueue.push(cb)
    return rafQueue.length
  })
  vi.stubGlobal('cancelAnimationFrame', vi.fn())
  container = document.createElement('div')
  document.body.appendChild(container)
})

afterEach(async () => {
  if (root) {
    const r = root
    root = null
    await act(async () => {
      r.unmount()
    })
  }
  container?.remove()
  container = null
  useConnection.setState({ client: null })
  vi.useRealTimers()
  localStorage.clear()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

async function flushRaf() {
  await act(async () => {
    const batch = rafQueue.splice(0, rafQueue.length)
    for (const cb of batch) cb(performance.now())
  })
}

async function mountViewer(opts: { windowId?: string; reply?: WindowOpenReply; active?: boolean } = {}) {
  const reply = opts.reply ?? makeOpenReply()
  const { client, calls } = createFakeClient(reply)
  useConnection.setState({ client })
  root = createRoot(container!)
  await act(async () => {
    root!.render(createElement(WindowViewer, { windowId: opts.windowId ?? 'w-42', title: 'Editor', app: 'TextEdit', active: opts.active }))
  })
  await vi.waitFor(() => expect(FakeWebSocket.last).not.toBeNull())
  const ws = FakeWebSocket.last!
  await act(async () => {
    ws.open()
  })
  const canvas = container!.querySelector('canvas')!
  const viewport = canvas.parentElement as HTMLDivElement
  const rerender = async (props: { active?: boolean }) => {
    await act(async () => {
      root!.render(createElement(WindowViewer, { windowId: opts.windowId ?? 'w-42', title: 'Editor', app: 'TextEdit', ...props }))
    })
  }
  return { ws, calls, canvas, viewport, rerender }
}

describe('WindowViewer mounted DOM regressions', () => {
  test('#2: canvas uses h-full w-full object-contain, maps against canvas rect, and ignores gutter clicks', async () => {
    const { ws, canvas, viewport } = await mountViewer({
      reply: makeOpenReply({ logical_w: 500, logical_h: 500 }),
    })

    // Canvas must fill container with object-contain so CSS sizing matches computeLetterboxRect.
    expect(canvas.className).toContain('h-full')
    expect(canvas.className).toContain('w-full')
    expect(canvas.className).toContain('object-contain')
    expect(canvas.className).not.toContain('max-h-full')
    expect(canvas.className).not.toContain('max-w-full')

    // Pillarboxed canvas: 1000×500 box hosting 500×500 window -> painted X is [100+250, 100+750] = [350, 850].
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
      left: 100,
      top: 50,
      right: 1100,
      bottom: 550,
      width: 1000,
      height: 500,
      x: 100,
      y: 50,
      toJSON: () => ({}),
    })

    // Left and right gutter clicks must be completely ignored.
    await act(async () => {
      dispatchPointer(viewport, 'pointerdown', { clientX: 200, clientY: 200 })
      dispatchPointer(viewport, 'pointerup', { clientX: 200, clientY: 200 })
      dispatchPointer(viewport, 'pointerdown', { clientX: 900, clientY: 200 })
      dispatchPointer(viewport, 'pointerup', { clientX: 900, clientY: 200 })
    })
    expect(ws.decodedControlMsgs()).toEqual([])

    // Interior center click (600, 300) projects to (250, 250).
    await act(async () => {
      dispatchPointer(viewport, 'pointerdown', { clientX: 600, clientY: 300 })
      dispatchPointer(viewport, 'pointerup', { clientX: 600, clientY: 300 })
    })
    const msgs = ws.decodedControlMsgs()
    expect(msgs).toHaveLength(2)
    expect(msgs[0]).toMatchObject({ op: 'input', event: { kind: 'mouse_down', x: 250, y: 250, click_count: 1 } })
    expect(msgs[1]).toMatchObject({ op: 'input', event: { kind: 'mouse_up', x: 250, y: 250, click_count: 1 } })
  })

  test('#4: tracks desktop multi-click count (1, 2, 3) even though PointerEvent.detail is 0', async () => {
    const { ws, canvas, viewport } = await mountViewer({
      reply: makeOpenReply({ logical_w: 500, logical_h: 500 }),
    })
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      right: 500,
      bottom: 500,
      width: 500,
      height: 500,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    let now = 10_000
    vi.spyOn(Date, 'now').mockImplementation(() => now)

    await act(async () => {
      dispatchPointer(viewport, 'pointerdown', { clientX: 120, clientY: 120, detail: 0 })
      dispatchPointer(viewport, 'pointerup', { clientX: 120, clientY: 120, detail: 0 })
      now += 150
      dispatchPointer(viewport, 'pointerdown', { clientX: 122, clientY: 121, detail: 0 })
      dispatchPointer(viewport, 'pointerup', { clientX: 122, clientY: 121, detail: 0 })
      now += 150
      dispatchPointer(viewport, 'pointerdown', { clientX: 121, clientY: 120, detail: 0 })
      dispatchPointer(viewport, 'pointerup', { clientX: 121, clientY: 120, detail: 0 })
    })

    const clickCounts = ws
      .decodedControlMsgs()
      .map((m) => (m.op === 'input' && (m.event.kind === 'mouse_down' || m.event.kind === 'mouse_up') ? m.event.click_count : null))
    expect(clickCounts).toEqual([1, 1, 2, 2, 3, 3])
  })

  test('#6: sends control_mode and focus over open binary channel first, and carries server-resolved window_id for RPC fallbacks', async () => {
    const reply = makeOpenReply({
      window_id: 'wl-pw-42',
      capabilities: {
        background_input: true,
        resize: true,
        virtual_display: true,
        take_control: true,
        encoder: 'vaapi',
        platform: 'linux-wayland',
      },
    })
    const { ws, calls, canvas, viewport } = await mountViewer({ windowId: 'wl-pick', reply })

    // Carrying resolved window_id must NOT trigger a second window_open reconnect.
    expect(calls.filter((c) => c.method === 'window_open')).toHaveLength(1)

    const takeControlBtn = container!.querySelector<HTMLButtonElement>('[data-window-take-control]')!
    const popOutBtn = container!.querySelector<HTMLButtonElement>('[data-window-popout-focus]')!
    expect(takeControlBtn).not.toBeNull()
    expect(popOutBtn).not.toBeNull()

    // While binary WS is open, control_mode and focus must go over the binary channel (no unary RPCs).
    await act(async () => {
      takeControlBtn.click()
      popOutBtn.click()
    })
    expect(ws.decodedControlMsgs()).toEqual([
      { op: 'control_mode', mode: 'hid' },
      { op: 'focus', pop_out: true },
    ])
    expect(calls.filter((c) => c.method === 'window_control_mode' || c.method === 'window_focus')).toHaveLength(0)

    // When the binary channel is closed/unavailable, RPC fallbacks must carry the server-resolved window_id ('wl-pw-42'), not 'wl-pick'.
    ws.readyState = 3
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      right: 500,
      bottom: 500,
      width: 500,
      height: 500,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    await act(async () => {
      takeControlBtn.click()
      popOutBtn.click()
      dispatchPointer(viewport, 'pointerdown', { clientX: 100, clientY: 100 })
    })

    const modeCall = calls.find((c) => c.method === 'window_control_mode')
    const focusCall = calls.find((c) => c.method === 'window_focus')
    const inputCall = calls.find((c) => c.method === 'window_input')
    expect(modeCall?.params[0]).toBe('wl-pw-42')
    expect(modeCall?.params[1]).toBe('pid')
    expect(focusCall?.params[0]).toBe('wl-pw-42')
    expect(focusCall?.params[1]).toBe(true)
    expect(inputCall?.params[0]).toBe('wl-pw-42')
  })

  test('#13: registers non-passive wheel listener via useEffect, calls preventDefault inside painted area, ignores gutter, and cleans up on unmount', async () => {
    const addSpy = vi.spyOn(HTMLElement.prototype, 'addEventListener')
    const removeSpy = vi.spyOn(HTMLElement.prototype, 'removeEventListener')

    const { ws, canvas, viewport } = await mountViewer({
      reply: makeOpenReply({ logical_w: 500, logical_h: 500 }),
    })

    const wheelCalls = addSpy.mock.calls.filter(([type]) => type === 'wheel')
    expect(wheelCalls.length).toBeGreaterThanOrEqual(1)
    expect(wheelCalls.some(([, , opts]) => typeof opts === 'object' && opts !== null && opts.passive === false)).toBe(true)

    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      right: 1000,
      bottom: 500,
      width: 1000,
      height: 500,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    // Gutter wheel (clientX = 100 < drawX 250): not prevented, no scroll input.
    const gutterWheel = new WheelEvent('wheel', {
      bubbles: true,
      cancelable: true,
      clientX: 100,
      clientY: 250,
      deltaX: 0,
      deltaY: 40,
      deltaMode: 0,
    })
    await act(async () => {
      viewport.dispatchEvent(gutterWheel)
    })
    await flushRaf()
    expect(gutterWheel.defaultPrevented).toBe(false)
    expect(ws.decodedControlMsgs()).toEqual([])

    // Interior wheel (clientX = 500, clientY = 250 -> logical 250, 250): prevented & coalesced per rAF.
    const wheel1 = new WheelEvent('wheel', {
      bubbles: true,
      cancelable: true,
      clientX: 500,
      clientY: 250,
      deltaX: 5,
      deltaY: 20,
      deltaMode: 0,
    })
    const wheel2 = new WheelEvent('wheel', {
      bubbles: true,
      cancelable: true,
      clientX: 500,
      clientY: 250,
      deltaX: 3,
      deltaY: 15,
      deltaMode: 0,
    })
    await act(async () => {
      viewport.dispatchEvent(wheel1)
      viewport.dispatchEvent(wheel2)
    })
    expect(wheel1.defaultPrevented).toBe(true)
    expect(wheel2.defaultPrevented).toBe(true)
    await flushRaf()

    expect(ws.decodedControlMsgs()).toEqual([
      {
        op: 'input',
        event: {
          kind: 'scroll',
          x: 250,
          y: 250,
          dx: 8,
          dy: 35,
          pixel_delta: true,
          modifiers: { shift: false, ctrl: false, alt: false, meta: false },
        },
      },
    ])

    // Unmount cleans up the native wheel listener.
    const r = root!
    root = null
    await act(async () => {
      r.unmount()
    })
    expect(removeSpy.mock.calls.some(([type]) => type === 'wheel')).toBe(true)
  })
})

// ---------------------------------------------------------------------------
// Touch modes: direct touch fixes + trackpad mode, focus/warp on open and activation.
// ---------------------------------------------------------------------------

const MODE_KEY = 'theuth.window.touchMode'
type Finger = { id: number; x: number; y: number }

function touch(target: EventTarget, type: 'touchstart' | 'touchmove' | 'touchend' | 'touchcancel', touches: Finger[], changed: Finger[]) {
  const list = (a: Finger[]) => Object.assign(a.map((t) => ({ identifier: t.id, clientX: t.x, clientY: t.y })), { item: (i: number) => a[i] })
  const ev = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(ev, 'touches', { value: list(touches) })
  Object.defineProperty(ev, 'changedTouches', { value: list(changed) })
  target.dispatchEvent(ev)
}

const rect500 = (w = 500, h = 500) => ({ left: 0, top: 0, right: w, bottom: h, width: w, height: h, x: 0, y: 0, toJSON: () => ({}) })

function stubCoarsePointer() {
  vi.stubGlobal('matchMedia', (q: string) => ({
    matches: q.includes('pointer: coarse'),
    media: q,
    addEventListener() {},
    removeEventListener() {},
  }))
}

/** A virtual clock shared by `Date.now` and fake `setTimeout`s (installed after mount: mounting uses real timers). */
function installClock() {
  const clock = { now: 10_000 }
  vi.spyOn(Date, 'now').mockImplementation(() => clock.now)
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const advance = async (ms: number) => {
    clock.now += ms
    await act(async () => {
      vi.advanceTimersByTime(ms)
    })
  }
  return { clock, advance }
}

const mouseMsgs = (ws: FakeWebSocket) =>
  ws
    .decodedControlMsgs()
    .flatMap((m) =>
      m.op === 'input' && m.event.kind !== 'scroll'
        ? [`${m.event.kind}${'button' in m.event ? `:${m.event.button}:${m.event.click_count}` : ''}@${'x' in m.event ? `${m.event.x},${m.event.y}` : ''}`]
        : [],
    )

const jpegFrame = () =>
  encodeWindowFrame({ frameType: FrameType.JpegFrame, flags: 0, gopId: 0, seq: 1, ptsUs: 0, widthPx: 500, heightPx: 500, logicalW: 500, logicalH: 500 }, new Uint8Array([1, 2, 3]))

async function sendFrame(ws: FakeWebSocket) {
  await act(async () => {
    const bytes = jpegFrame()
    ws.onmessage?.({ data: bytes.buffer } as MessageEvent)
  })
}

describe('touch mode toggle', () => {
  test('hidden on mouse devices, shown on touch devices with aria-pressed, persisted and restored', async () => {
    await mountViewer()
    expect(container!.querySelector('[data-window-touch-mode]')).toBeNull()
    await act(async () => {
      root!.unmount()
    })
    root = null

    stubCoarsePointer()
    await mountViewer()
    const btn = () => container!.querySelector<HTMLButtonElement>('[data-window-touch-mode]')!
    expect(btn()).not.toBeNull()
    expect(btn().getAttribute('aria-label')).toBe('Trackpad mode')
    expect(btn().getAttribute('title')).toMatch(/drag moves a cursor/i)
    expect(btn().getAttribute('aria-pressed')).toBe('false')
    expect(btn().className).toMatch(/size-11|min-h-11/)
    await act(async () => {
      btn().click()
    })
    expect(btn().getAttribute('aria-pressed')).toBe('true')
    expect(localStorage.getItem(MODE_KEY)).toBe('trackpad')

    await act(async () => {
      root!.unmount()
    })
    root = null
    FakeWebSocket.instances = []
    FakeWebSocket.last = null
    await mountViewer()
    expect(btn().getAttribute('aria-pressed')).toBe('true')

    await act(async () => {
      btn().click()
    })
    expect(btn().getAttribute('aria-pressed')).toBe('false')
    expect(localStorage.getItem(MODE_KEY)).toBe('direct')
  })

  test('an invalid stored value falls back to direct', async () => {
    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'bogus')
    await mountViewer()
    expect(container!.querySelector('[data-window-touch-mode]')!.getAttribute('aria-pressed')).toBe('false')
    expect(container!.querySelector('[data-window-trackpad-cursor]')).toBeNull()
  })
})

describe('trackpad mode in the viewer', () => {
  test('a tap clicks at the cursor (window centre), not at the finger; drags move the cursor relatively', async () => {
    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'trackpad')
    const { ws, canvas, viewport } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    const { advance } = installClock()

    const f = (x: number, y: number): Finger => ({ id: 1, x, y })
    await act(async () => touch(viewport, 'touchstart', [f(10, 10)], [f(10, 10)]))
    await advance(50)
    await act(async () => touch(viewport, 'touchend', [], [f(10, 10)]))
    expect(mouseMsgs(ws)).toEqual(['mouse_down:left:1@250,250', 'mouse_up:left:1@250,250'])

    // Slow 20 px drag (0.1 px/ms, gain 1): cursor 250 -> 270; no jump to the finger.
    await advance(1000)
    await act(async () => touch(viewport, 'touchstart', [f(400, 400)], [f(400, 400)]))
    await advance(200)
    await act(async () => touch(viewport, 'touchmove', [f(420, 400)], [f(420, 400)]))
    expect(mouseMsgs(ws).slice(2)).toEqual(['move@270,250'])
    await act(async () => touch(viewport, 'touchend', [], [f(420, 400)]))
    await advance(1000)
    await act(async () => touch(viewport, 'touchstart', [f(5, 5)], [f(5, 5)]))
    await advance(50)
    await act(async () => touch(viewport, 'touchend', [], [f(5, 5)]))
    expect(mouseMsgs(ws).slice(3)).toEqual(['mouse_down:left:1@270,250', 'mouse_up:left:1@270,250'])
  })

  test('a tap clicks at the drawn cursor on a non-centre row: y fraction 0.2 -> 100, 0.85 -> 425 (never mirrored)', async () => {
    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'trackpad')
    const { ws, canvas, viewport } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    const { advance } = installClock()

    // Slow vertical drag (5 px / 100 ms = 0.05 px/ms, gain 1) that parks the cursor `dy` px away from where it was.
    const dragY = async (from: number, dy: number) => {
      const f = (y: number): Finger => ({ id: 1, x: 300, y })
      await act(async () => touch(viewport, 'touchstart', [f(from)], [f(from)]))
      await advance(200)
      const sign = dy < 0 ? -1 : 1
      for (let i = 1; i <= Math.abs(dy) / 5; i++) {
        await advance(100)
        await act(async () => touch(viewport, 'touchmove', [f(from + sign * 5 * i)], [f(from + sign * 5 * i)]))
      }
      await act(async () => touch(viewport, 'touchend', [], [f(from + dy)]))
      await advance(1000)
    }
    const tapAt = async (x: number, y: number) => {
      const f: Finger = { id: 1, x, y }
      await act(async () => touch(viewport, 'touchstart', [f], [f]))
      await advance(50)
      await act(async () => touch(viewport, 'touchend', [], [f]))
      await advance(1000)
    }
    // Percent of the surface: jsdom has no layout, so the painted rect is unmeasured.
    const cursorEl = container!.querySelector<HTMLElement>('[data-window-trackpad-cursor]')!

    // Cursor 0.5 -> 0.2 (150 px up). The finger taps at the bottom of the window, far from the cursor.
    await dragY(400, -150)
    const moves = mouseMsgs(ws)
    expect(moves[moves.length - 1]).toBe('move@250,100')
    await tapAt(250, 480)
    expect(mouseMsgs(ws).slice(moves.length)).toEqual(['mouse_down:left:1@250,100', 'mouse_up:left:1@250,100'])
    expect(parseFloat(cursorEl.style.top)).toBeCloseTo(20, 6)

    // Cursor 0.2 -> 0.85 (325 px down). The finger taps at the top.
    await dragY(20, 325)
    await tapAt(250, 5)
    const all = mouseMsgs(ws)
    expect(all.slice(-2)).toEqual(['mouse_down:left:1@250,425', 'mouse_up:left:1@250,425'])
    expect(parseFloat(cursorEl.style.top)).toBeCloseTo(85, 6)
  })

  test('two-finger move scrolls at the cursor', async () => {
    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'trackpad')
    const { ws, canvas, viewport } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    installClock()
    const a = (y: number): Finger => ({ id: 1, x: 100, y })
    const b = (y: number): Finger => ({ id: 2, x: 160, y })
    await act(async () => touch(viewport, 'touchstart', [a(200)], [a(200)]))
    await act(async () => touch(viewport, 'touchstart', [a(200), b(200)], [b(200)]))
    await act(async () => touch(viewport, 'touchmove', [a(150), b(150)], [a(150), b(150)]))
    const scrolls = ws.decodedControlMsgs().flatMap((m) => (m.op === 'input' && m.event.kind === 'scroll' ? [m.event] : []))
    expect(scrolls.length).toBeGreaterThan(0)
    expect(scrolls[0]).toMatchObject({ x: 250, y: 250, pixel_delta: true })
    expect(scrolls.reduce((s, e) => s + e.dy, 0)).toBe(50)
    await act(async () => touch(viewport, 'touchend', [b(150)], [a(150)]))
    await act(async () => touch(viewport, 'touchend', [], [b(150)]))
    expect(mouseMsgs(ws)).toEqual([])
  })

  test('the cursor is drawn in trackpad mode only, and survives the reconnecting overlay', async () => {
    await mountViewer()
    expect(container!.querySelector('[data-window-trackpad-cursor]')).toBeNull()
    await act(async () => {
      root!.unmount()
    })
    root = null

    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'trackpad')
    const { ws } = await mountViewer()
    const cursor = container!.querySelector('[data-window-trackpad-cursor]')
    expect(cursor).not.toBeNull()
    expect(cursor!.getAttribute('aria-hidden')).toBe('true')
    expect(cursor!.getAttribute('class')).toContain('pointer-events-none')

    await act(async () => {
      ws.readyState = 3
      ws.onclose?.(new Event('close') as CloseEvent)
    })
    expect(container!.querySelector('[data-window-overlay="reconnecting"]')).not.toBeNull()
    expect(container!.querySelector('[data-window-trackpad-cursor]')).toBe(cursor)
  })
})

describe('focus + pointer warp on open and activation', () => {
  const focusMsgs = (ws: FakeWebSocket) => ws.decodedControlMsgs().filter((m) => m.op === 'focus')

  test('first frame asks the host to focus without popping out and warp to the centre (once)', async () => {
    const { ws } = await mountViewer()
    expect(focusMsgs(ws)).toEqual([])
    await sendFrame(ws)
    await sendFrame(ws)
    expect(focusMsgs(ws)).toEqual([{ op: 'focus', pop_out: false, warp_to: { x: 0.5, y: 0.5 } }])
  })

  test('activating the pane sends one focus per activation, warping to the trackpad cursor', async () => {
    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'trackpad')
    const { ws, canvas, viewport, rerender } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    const { clock, advance } = installClock()
    await sendFrame(ws)
    expect(focusMsgs(ws)).toEqual([{ op: 'focus', pop_out: false, warp_to: { x: 0.5, y: 0.5 } }])

    // Move the cursor 20 px right (slow): 250 -> 270 = 0.54.
    const f = (x: number): Finger => ({ id: 1, x, y: 100 })
    await act(async () => touch(viewport, 'touchstart', [f(100)], [f(100)]))
    await advance(200)
    await act(async () => touch(viewport, 'touchmove', [f(120)], [f(120)]))
    await act(async () => touch(viewport, 'touchend', [], [f(120)]))

    await advance(1000)
    await rerender({ active: false })
    await advance(1000)
    await rerender({ active: true })
    expect(focusMsgs(ws)).toHaveLength(2)
    expect(focusMsgs(ws)[1]).toEqual({ op: 'focus', pop_out: false, warp_to: { x: 0.54, y: 0.5 } })

    // A flurry of activations inside 300 ms sends nothing more.
    clock.now += 50
    await rerender({ active: false })
    await rerender({ active: true })
    expect(focusMsgs(ws)).toHaveLength(2)
  })

  test('a window that is not active does not ask for focus on its first frame; it does once activated', async () => {
    const { ws, rerender } = await mountViewer({ active: false })
    await sendFrame(ws)
    expect(focusMsgs(ws)).toEqual([])
    await rerender({ active: true })
    expect(focusMsgs(ws)).toEqual([{ op: 'focus', pop_out: false, warp_to: { x: 0.5, y: 0.5 } }])
  })

  test('the pop-out button still sends pop_out true with no warp_to', async () => {
    stubCoarsePointer()
    localStorage.setItem(MODE_KEY, 'trackpad')
    const { ws } = await mountViewer()
    await act(async () => {
      container!.querySelector<HTMLButtonElement>('[data-window-popout-focus]')!.click()
    })
    expect(focusMsgs(ws)).toEqual([{ op: 'focus', pop_out: true }])
  })
})

describe('direct touch fixes', () => {
  test('a long press right-clicks once; lifting the finger does not left-click', async () => {
    const { ws, canvas, viewport } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    const { advance } = installClock()
    const f: Finger = { id: 1, x: 100, y: 120 }
    await act(async () => touch(viewport, 'touchstart', [f], [f]))
    await advance(460)
    expect(mouseMsgs(ws)).toEqual(['mouse_down:right:1@100,120', 'mouse_up:right:1@100,120'])
    await act(async () => touch(viewport, 'touchend', [], [f]))
    expect(mouseMsgs(ws)).toEqual(['mouse_down:right:1@100,120', 'mouse_up:right:1@100,120'])
  })

  test('a tap still left-clicks where the finger lands', async () => {
    const { ws, canvas, viewport } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    installClock()
    const f: Finger = { id: 1, x: 100, y: 120 }
    await act(async () => touch(viewport, 'touchstart', [f], [f]))
    await act(async () => touch(viewport, 'touchend', [], [f]))
    expect(mouseMsgs(ws)).toEqual(['mouse_down:left:1@100,120', 'mouse_up:left:1@100,120'])
  })

  test('ending a two-finger scroll never clicks, even for a finger that lands right after', async () => {
    const { ws, canvas, viewport } = await mountViewer()
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    const { advance } = installClock()
    const a = (y: number): Finger => ({ id: 1, x: 100, y })
    const b = (y: number): Finger => ({ id: 2, x: 160, y })
    await act(async () => touch(viewport, 'touchstart', [a(200)], [a(200)]))
    await act(async () => touch(viewport, 'touchstart', [a(200), b(200)], [b(200)]))
    await act(async () => touch(viewport, 'touchmove', [a(150), b(150)], [a(150), b(150)]))
    await act(async () => touch(viewport, 'touchend', [b(150)], [a(150)]))
    await act(async () => touch(viewport, 'touchend', [], [b(150)]))
    expect(mouseMsgs(ws)).toEqual([])
    // Stray touch 50 ms after the scroll ended.
    await advance(50)
    await act(async () => touch(viewport, 'touchstart', [a(150)], [a(150)]))
    await act(async () => touch(viewport, 'touchend', [], [a(150)]))
    expect(mouseMsgs(ws)).toEqual([])
    // A deliberate tap afterwards works.
    await advance(500)
    await act(async () => touch(viewport, 'touchstart', [a(150)], [a(150)]))
    await act(async () => touch(viewport, 'touchend', [], [a(150)]))
    expect(mouseMsgs(ws)).toEqual(['mouse_down:left:1@100,150', 'mouse_up:left:1@100,150'])
  })
})

describe('move gate: moves are sent only while theuth has focus and the pointer is over the canvas', () => {
  const moves = (ws: FakeWebSocket) => mouseMsgs(ws).filter((m) => m.startsWith('move@'))
  const focusState = (focused: boolean) => {
    vi.spyOn(document, 'hasFocus').mockReturnValue(focused)
    window.dispatchEvent(new Event(focused ? 'focus' : 'blur'))
  }
  const move = (viewport: HTMLElement, x = 100, y = 120) => dispatchPointer(viewport, 'pointermove', { clientX: x, clientY: y })

  async function mountGate() {
    vi.spyOn(document, 'hasFocus').mockReturnValue(true)
    const m = await mountViewer()
    vi.spyOn(m.canvas, 'getBoundingClientRect').mockReturnValue(rect500())
    return m
  }

  test('focused with the pointer over the canvas: a mouse move is sent', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      move(viewport)
    })
    await flushRaf()
    expect(moves(ws)).toEqual(['move@100,120'])
  })

  test('unfocused window: pointermove sends nothing and schedules no frame', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => focusState(false))
    rafQueue = []
    await act(async () => move(viewport))
    expect(rafQueue).toHaveLength(0)
    await flushRaf()
    expect(moves(ws)).toEqual([])
  })

  test('a hidden document sends nothing even if hasFocus is true', async () => {
    const { ws, viewport } = await mountGate()
    const vis = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
    await act(async () => document.dispatchEvent(new Event('visibilitychange')))
    await act(async () => move(viewport))
    await flushRaf()
    expect(moves(ws)).toEqual([])
    vis.mockReturnValue('visible')
    await act(async () => document.dispatchEvent(new Event('visibilitychange')))
    await act(async () => move(viewport))
    await flushRaf()
    expect(moves(ws)).toEqual(['move@100,120'])
  })

  test('focus returning resumes on the next real move, with no synthetic move', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      focusState(false)
    })
    await act(async () => focusState(true))
    await flushRaf()
    expect(moves(ws)).toEqual([])
    await act(async () => move(viewport, 30, 40))
    await flushRaf()
    expect(moves(ws)).toEqual(['move@30,40'])
  })

  test('after pointerleave a move is dropped until pointerenter', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      dispatchPointer(viewport, 'pointerleave', { clientX: 900, clientY: 120 })
    })
    rafQueue = []
    await act(async () => move(viewport))
    expect(rafQueue).toHaveLength(0)
    await flushRaf()
    expect(moves(ws)).toEqual([])
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      move(viewport)
    })
    await flushRaf()
    expect(moves(ws)).toEqual(['move@100,120'])
  })

  test('a move whose target is outside the canvas is dropped', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      dispatchPointer(document.body, 'pointermove', { clientX: 100, clientY: 120 })
    })
    await flushRaf()
    expect(moves(ws)).toEqual([])
  })

  test('a frame already scheduled when focus is lost sends nothing', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      move(viewport)
    })
    expect(rafQueue).toHaveLength(1)
    await act(async () => focusState(false))
    expect(cancelAnimationFrame).toHaveBeenCalled()
    await flushRaf()
    expect(moves(ws)).toEqual([])
  })

  test('a frame already scheduled when the pointer leaves sends nothing', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      move(viewport)
      dispatchPointer(viewport, 'pointerleave', { clientX: 900, clientY: 120 })
    })
    await flushRaf()
    expect(moves(ws)).toEqual([])
  })

  test('a held-button drag keeps moving after the pointer leaves, but not after blur; buttons are never gated', async () => {
    const { ws, viewport } = await mountGate()
    await act(async () => {
      dispatchPointer(viewport, 'pointerenter', { clientX: 100, clientY: 120 })
      dispatchPointer(viewport, 'pointerdown', { clientX: 100, clientY: 120 })
      dispatchPointer(viewport, 'pointerleave', { clientX: 900, clientY: 120 })
    })
    await act(async () => move(viewport, 200, 220))
    await flushRaf()
    expect(moves(ws)).toEqual(['move@200,220'])
    await act(async () => focusState(false))
    await act(async () => move(viewport, 300, 320))
    await flushRaf()
    expect(moves(ws)).toEqual(['move@200,220'])
    // Release while unfocused still goes out.
    await act(async () => dispatchPointer(viewport, 'pointerup', { clientX: 300, clientY: 320 }))
    expect(mouseMsgs(ws).at(-1)).toBe('mouse_up:left:1@300,320')
  })

  test('listeners are removed on unmount', async () => {
    const add = vi.spyOn(window, 'addEventListener')
    const remove = vi.spyOn(window, 'removeEventListener')
    await mountGate()
    const added = add.mock.calls.filter(([t]) => t === 'blur' || t === 'focus').length
    expect(added).toBeGreaterThan(0)
    await act(async () => {
      root!.unmount()
    })
    root = null
    expect(remove.mock.calls.filter(([t]) => t === 'blur' || t === 'focus')).toHaveLength(added)
  })
})

describe('WindowViewer whole-desktop mode (viewing default, take-control toggle, display picker, pinch-zoom)', () => {
  const twoDisplays = [
    {
      id: 'display-1',
      index: 1,
      native_id: 1,
      name: 'Built-in Retina Display',
      main: true,
      x: 0,
      y: 0,
      width: 1512,
      height: 982,
      scale: 2,
    },
    {
      id: 'display-2',
      index: 2,
      native_id: 2,
      name: 'Studio Display',
      main: false,
      x: 1512,
      y: 0,
      width: 2560,
      height: 1440,
      scale: 2,
    },
  ]

  test('starts in view-only mode sending zero input until Take control is toggled, and stops sending input on Hand back', async () => {
    const reply = makeOpenReply({
      window_id: 'display-1',
      title: 'Built-in Retina Display',
      app: 'Desktop',
      logical_w: 1000,
      logical_h: 500,
      interactive: true,
      control_mode: 'hid',
      capabilities: {
        background_input: false,
        resize: false,
        virtual_display: false,
        take_control: true,
        encoder: 'videotoolbox',
        platform: 'macos',
      },
    })
    const calls: Array<{ method: string; params: unknown[] }> = []
    const client = {
      loopback: true,
      call: vi.fn(async (method: string, params: unknown[] = []) => {
        calls.push({ method, params })
        if (method === 'window_open') return reply
        if (method === 'desktop_status') {
          return {
            available: true,
            has_display: true,
            capture_permission: true,
            input_permission: true,
            interactive: true,
            reason: null,
            platform: 'macos',
            displays: twoDisplays,
            viewing_count: 1,
          }
        }
        return null
      }),
    }
    useConnection.setState({ client: client as never, state: 'open' })

    container = document.createElement('div')
    document.body.appendChild(container)
    root = createRoot(container)
    await act(async () => {
      root!.render(createElement(WindowViewer, { windowId: 'display-1', title: 'Mac Desktop', app: 'Desktop' }))
    })
    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })

    const ws = FakeWebSocket.instances.at(-1)!
    await act(async () => {
      ws.open()
    })
    await act(async () => {
      await Promise.resolve()
    })

    const canvas = container.querySelector('canvas')!
    const viewport = container.querySelector<HTMLDivElement>('[aria-label^="Live desktop"]')!
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      right: 1000,
      bottom: 500,
      width: 1000,
      height: 500,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    // Default state: viewing only, no amber controlling ring, zero input sent on click/key.
    expect(container.querySelector('[data-desktop-control-state]')?.getAttribute('data-desktop-control-state')).toBe('viewing')
    expect(container.querySelector('[data-desktop-controlling]')).toBeNull()
    expect(container.querySelector('[data-desktop-display-picker]')).not.toBeNull()

    await act(async () => {
      dispatchPointer(viewport, 'pointerdown', { clientX: 500, clientY: 250 })
      dispatchPointer(viewport, 'pointerup', { clientX: 500, clientY: 250 })
      viewport.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyA', key: 'a', bubbles: true }))
    })
    expect(ws.decodedControlMsgs()).toEqual([])

    // Click "Take control" -> switches to controlling, enables input.
    const toggleBtn = container.querySelector<HTMLButtonElement>('[data-desktop-take-control]')!
    expect(toggleBtn.textContent).toContain('Take control')
    await act(async () => {
      toggleBtn.click()
    })
    expect(container.querySelector('[data-desktop-control-state]')?.getAttribute('data-desktop-control-state')).toBe('controlling')
    expect(container.querySelector('[data-desktop-controlling="true"]')).not.toBeNull()
    expect(toggleBtn.textContent).toContain('Hand back')

    await act(async () => {
      dispatchPointer(viewport, 'pointerdown', { clientX: 500, clientY: 250 })
      dispatchPointer(viewport, 'pointerup', { clientX: 500, clientY: 250 })
    })
    expect(ws.decodedControlMsgs()).toHaveLength(2)
    expect(ws.decodedControlMsgs()[0]).toMatchObject({
      op: 'input',
      event: { kind: 'mouse_down', x: 500, y: 250 },
    })

    // Click "Hand back" -> returns to viewing mode, stops sending input.
    await act(async () => {
      toggleBtn.click()
    })
    const before = ws.decodedControlMsgs().length
    await act(async () => {
      dispatchPointer(viewport, 'pointerdown', { clientX: 200, clientY: 100 })
      dispatchPointer(viewport, 'pointerup', { clientX: 200, clientY: 100 })
    })
    expect(ws.decodedControlMsgs()).toHaveLength(before)

    // 2-finger pinch zoom scales the canvas while sending zero host input.
    const makeTouch = (id: number, x: number, y: number) => ({ identifier: id, clientX: x, clientY: y })
    const startEv = new Event('touchstart', { bubbles: true, cancelable: true })
    Object.defineProperty(startEv, 'touches', { value: [makeTouch(1, 400, 250), makeTouch(2, 600, 250)] })
    Object.defineProperty(startEv, 'changedTouches', { value: [makeTouch(1, 400, 250), makeTouch(2, 600, 250)] })
    const moveEv = new Event('touchmove', { bubbles: true, cancelable: true })
    Object.defineProperty(moveEv, 'touches', { value: [makeTouch(1, 300, 250), makeTouch(2, 700, 250)] })
    Object.defineProperty(moveEv, 'changedTouches', { value: [makeTouch(1, 300, 250), makeTouch(2, 700, 250)] })
    await act(async () => {
      viewport.dispatchEvent(startEv)
      viewport.dispatchEvent(moveEv)
    })
    const resetZoomBtn = container.querySelector<HTMLButtonElement>('[data-desktop-zoom-reset]')
    expect(resetZoomBtn).not.toBeNull()
    expect(resetZoomBtn?.textContent).toContain('2.0×')
    expect(ws.decodedControlMsgs()).toHaveLength(before)

    await act(async () => {
      resetZoomBtn!.click()
    })
    expect(container.querySelector('[data-desktop-zoom-reset]')).toBeNull()
  })

  test('shows locked state instead of error/Reconnect when session_locked arrives, and auto-resumes on video frame', async () => {
    const reply = makeOpenReply({
      window_id: 'display-1',
      title: '\\\\.\\DISPLAY1',
      app: 'Desktop',
      codec: 'jpeg',
      logical_w: 1536,
      logical_h: 864,
      capabilities: {
        background_input: false,
        resize: false,
        virtual_display: false,
        take_control: true,
        encoder: 'mediafoundation',
        platform: 'windows',
      },
    })
    const { client } = createFakeClient(reply)
    useConnection.setState({ client })
    root = createRoot(container!)
    await act(async () => {
      root!.render(
        createElement(WindowViewer, {
          windowId: 'display-1',
          title: 'P50 Desktop',
          app: 'Desktop',
          engine: '69ceb45674',
        }),
      )
    })
    await vi.waitFor(() => expect(FakeWebSocket.last).not.toBeNull())
    const ws = FakeWebSocket.last!
    await act(async () => {
      ws.open()
    })

    // Host sends session_locked immediately on open while workstation is locked.
    const lockedPayload = new TextEncoder().encode(
      JSON.stringify({
        message: 'P50 is locked — unlock it to view; the view resumes automatically',
        recoverable: true,
        code: ERROR_CODE_SESSION_LOCKED,
      }),
    )
    const lockedFrame = encodeWindowFrame(
      {
        frameType: FrameType.Error,
        flags: 0,
        gopId: 0,
        seq: 0,
        ptsUs: 0,
        widthPx: 0,
        heightPx: 0,
        logicalW: 0,
        logicalH: 0,
      },
      lockedPayload,
    )
    await act(async () => {
      ws.onmessage?.(new MessageEvent('message', { data: lockedFrame.buffer }))
    })

    // Shows accurate locked overlay — NOT failed overlay, NO Reconnect button inside overlay.
    const lockedEl = container!.querySelector('[data-window-locked]')
    expect(lockedEl).not.toBeNull()
    expect(lockedEl!.textContent).toContain('P50 is locked — unlock it to view; the view resumes automatically')
    expect(lockedEl!.textContent).not.toContain('Reconnect')
    expect(lockedEl!.textContent).not.toContain('permission denied')
    expect(container!.querySelector('[data-window-overlay="failed"]')).toBeNull()
    expect(container!.querySelector('[data-window-status="locked"]')).not.toBeNull()
    expect(container!.querySelector<HTMLButtonElement>('[data-desktop-take-control]')?.disabled).toBe(true)

    // Workstation unlocks and host sends first video frame -> locked overlay clears automatically.
    const jpegFrame = encodeWindowFrame(
      {
        frameType: FrameType.JpegFrame,
        flags: 0,
        gopId: 1,
        seq: 1,
        ptsUs: 1000,
        widthPx: 1440,
        heightPx: 810,
        logicalW: 1536,
        logicalH: 864,
      },
      new Uint8Array([0xff, 0xd8, 0xff, 0xd9]),
    )
    await act(async () => {
      ws.onmessage?.(new MessageEvent('message', { data: jpegFrame.buffer }))
    })

    expect(container!.querySelector('[data-window-locked]')).toBeNull()
    expect(container!.querySelector('[data-window-status="connected"]')).not.toBeNull()
    expect(container!.querySelector<HTMLButtonElement>('[data-desktop-take-control]')?.disabled).toBe(false)

    // User takes control, then workstation locks mid-session -> control drops and locked state returns.
    await act(async () => {
      container!.querySelector<HTMLButtonElement>('[data-desktop-take-control]')!.click()
    })
    expect(container!.querySelector('[data-desktop-control-state="controlling"]')).not.toBeNull()

    await act(async () => {
      ws.onmessage?.(new MessageEvent('message', { data: lockedFrame.buffer }))
    })
    expect(container!.querySelector('[data-window-locked]')).not.toBeNull()
    expect(container!.querySelector('[data-desktop-control-state="locked"]')).not.toBeNull()
  })
})
