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
import { type ClientControlMsg, FrameType, type WindowOpenReply, decodeWindowFrame } from './wire'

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
  type: 'pointerdown' | 'pointerup' | 'pointermove',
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
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

async function flushRaf() {
  await act(async () => {
    const batch = rafQueue.splice(0, rafQueue.length)
    for (const cb of batch) cb(performance.now())
  })
}

async function mountViewer(opts: { windowId?: string; reply?: WindowOpenReply } = {}) {
  const reply = opts.reply ?? makeOpenReply()
  const { client, calls } = createFakeClient(reply)
  useConnection.setState({ client })
  root = createRoot(container!)
  await act(async () => {
    root!.render(createElement(WindowViewer, { windowId: opts.windowId ?? 'w-42', title: 'Editor', app: 'TextEdit' }))
  })
  await vi.waitFor(() => expect(FakeWebSocket.last).not.toBeNull())
  const ws = FakeWebSocket.last!
  await act(async () => {
    ws.open()
  })
  const canvas = container!.querySelector('canvas')!
  const viewport = canvas.parentElement as HTMLDivElement
  return { ws, calls, canvas, viewport }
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
