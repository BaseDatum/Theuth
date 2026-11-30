import '../settings/test-dom'
import { act, createElement as h, createRef } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const tauriEnv = vi.hoisted(() => ({
  tauri: false,
  pagePut: vi.fn<(...args: unknown[]) => Promise<string>>(),
  pageDrop: vi.fn<(...args: unknown[]) => Promise<void>>(),
}))

vi.mock('@/lib/tauri', () => ({
  isTauri: () => tauriEnv.tauri,
}))

vi.mock('@/lib/pages', () => ({
  pagePut: (...args: unknown[]) => tauriEnv.pagePut(...args),
  pageDrop: (...args: unknown[]) => tauriEnv.pageDrop(...args),
}))

import {
  buildBridgeScriptSource,
  DECK_BRIDGE_CHANNEL,
  handleDeckHtmlMessage,
  parseDeckGuestIntent,
} from './deck-html-bridge'
import {
  captureFrameSnapshotInDom,
  MAX_SNAPSHOT_PNG_BASE64,
} from './deck-html-snapshot'
import { DeckHtmlSection, type DeckHtmlSectionHandle } from './DeckHtmlSection'

const PNG_1X1_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC'

function makeMessageEvent(source: unknown, origin: string, data: unknown): MessageEvent {
  const ev = new MessageEvent('message', { origin, data })
  Object.defineProperty(ev, 'source', { value: source, configurable: true })
  return ev
}

/** Install a controllable mock `globalThis.Image` that fires `onload` asynchronously and captures assigned `src`. */
function mockGlobalImage(mode: 'load' | 'error' = 'load') {
  const loadedSrcs: string[] = []
  const OriginalImage = globalThis.Image
  class MockImage {
    onload: (() => void) | null = null
    onerror: (() => void) | null = null
    naturalWidth = 320
    naturalHeight = 180
    width = 320
    height = 180
    private _src = ''
    get src() {
      return this._src
    }
    set src(val: string) {
      this._src = val
      loadedSrcs.push(val)
      queueMicrotask(() => {
        if (mode === 'load') this.onload?.()
        else this.onerror?.()
      })
    }
  }
  ;(globalThis as unknown as { Image: typeof Image }).Image = MockImage as unknown as typeof Image
  return {
    loadedSrcs,
    restore() {
      ;(globalThis as unknown as { Image: typeof Image }).Image = OriginalImage
    },
  }
}

describe('Deck HTML bridge-assisted self-snapshot', () => {
  afterEach(() => {
    document.body.innerHTML = ''
    vi.restoreAllMocks()
  })

  it('replaces live <canvas> and <video> poster in the clone, strips <script>, preserves inline <svg>, and returns PNG base64', async () => {
    document.body.innerHTML = `
      <div id="wrap" style="color: rgb(255, 255, 255);">
        <canvas id="chart" width="200" height="100"></canvas>
        <svg id="spark" viewBox="0 0 20 10"><rect width="20" height="10" fill="red" /></svg>
        <video id="clip" poster="data:image/png;base64,UE9TVEVS"></video>
        <script>window.__shouldNotSerialize = true</script>
      </div>
    `
    const liveCanvas = document.getElementById('chart') as HTMLCanvasElement
    liveCanvas.toDataURL = vi.fn(() => 'data:image/png;base64,Q0FOVkFTX0NIQVJU')

    const imgMock = mockGlobalImage('load')
    const origCreateElement = document.createElement.bind(document)
    const drawImageSpy = vi.fn()
    const fillRectSpy = vi.fn()
    const rasterCanvasSizes: Array<{ w: number; h: number }> = []

    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const el = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = el as HTMLCanvasElement
        c.getContext = vi.fn(
          () =>
            ({
              fillStyle: '',
              fillRect: fillRectSpy,
              drawImage: drawImageSpy,
            }) as unknown as CanvasRenderingContext2D,
        ) as unknown as typeof c.getContext
        c.toDataURL = vi.fn(() => {
          rasterCanvasSizes.push({ w: c.width, h: c.height })
          return `data:image/png;base64,${PNG_1X1_B64}`
        })
      }
      return el
    }) as typeof document.createElement)

    try {
      const result = await captureFrameSnapshotInDom({
        width: 480,
        scale: 1.5,
        background: '#12100e',
        fontsTimeoutMs: 10,
        rafFallbackMs: 10,
      })

      expect(result.error).toBeUndefined()
      expect(result.errors).toBeUndefined()
      expect(result.png_base64).toBe(PNG_1X1_B64)
      expect(result.width).toBe(480)
      expect(result.height).toBeGreaterThan(0)
      expect(liveCanvas.toDataURL).toHaveBeenCalledWith('image/png')
      expect(drawImageSpy).toHaveBeenCalledTimes(1)
      expect(fillRectSpy).toHaveBeenCalledTimes(1)
      expect(rasterCanvasSizes[0]?.w).toBe(Math.round(480 * 1.5))

      expect(imgMock.loadedSrcs).toHaveLength(1)
      const svgMarkup = decodeURIComponent(
        imgMock.loadedSrcs[0]!.replace(/^data:image\/svg\+xml;charset=utf-8,/, ''),
      )
      expect(svgMarkup).toContain('<foreignObject')
      expect(svgMarkup).toContain('data:image/png;base64,Q0FOVkFTX0NIQVJU')
      expect(svgMarkup).toContain('data:image/png;base64,UE9TVEVS')
      expect(svgMarkup).toContain('id="spark"')
      expect(svgMarkup).not.toContain('__shouldNotSerialize')
      expect(svgMarkup).not.toContain('<script')
    } finally {
      imgMock.restore()
    }
  })

  it('records an error when a live <canvas> is tainted without aborting the snapshot', async () => {
    document.body.innerHTML = `<canvas id="tainted" width="120" height="60"></canvas><p>KPI</p>`
    const liveCanvas = document.getElementById('tainted') as HTMLCanvasElement
    liveCanvas.toDataURL = vi.fn(() => {
      throw new Error('Tainted canvases may not be exported')
    })

    const imgMock = mockGlobalImage('load')
    const origCreateElement = document.createElement.bind(document)
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const el = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = el as HTMLCanvasElement
        c.getContext = vi.fn(() => ({ fillStyle: '', fillRect: vi.fn(), drawImage: vi.fn() }) as unknown as CanvasRenderingContext2D) as unknown as typeof c.getContext
        c.toDataURL = vi.fn(() => `data:image/png;base64,${PNG_1X1_B64}`)
      }
      return el
    }) as typeof document.createElement)

    try {
      const result = await captureFrameSnapshotInDom({
        width: 300,
        scale: 1,
        fontsTimeoutMs: 10,
        rafFallbackMs: 10,
      })
      expect(result.png_base64).toBe(PNG_1X1_B64)
      expect(result.errors).toEqual(['canvas snapshot failed: Tainted canvases may not be exported'])
    } finally {
      imgMock.restore()
    }
  })

  it('falls back to returning serialized SVG markup when drawing <foreignObject> taints the in-frame canvas', async () => {
    document.body.innerHTML = `<div id="card">Hello WebKit</div>`
    const imgMock = mockGlobalImage('load')
    const origCreateElement = document.createElement.bind(document)
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const el = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = el as HTMLCanvasElement
        c.getContext = vi.fn(() => ({ fillStyle: '', fillRect: vi.fn(), drawImage: vi.fn() }) as unknown as CanvasRenderingContext2D) as unknown as typeof c.getContext
        c.toDataURL = vi.fn(() => {
          throw new Error('SecurityError: The operation is insecure.')
        })
      }
      return el
    }) as typeof document.createElement)

    try {
      const result = await captureFrameSnapshotInDom({
        width: 360,
        scale: 1.5,
        fontsTimeoutMs: 10,
        rafFallbackMs: 10,
      })
      expect(result.png_base64).toBeUndefined()
      expect(result.error).toBeUndefined()
      expect(result.svg).toContain('<svg ')
      expect(result.svg).toContain('Hello WebKit')
      expect(result.width).toBe(360)
    } finally {
      imgMock.restore()
    }
  })

  it('downscales across the scale ladder when PNG exceeds maxBase64Bytes and errors if still over cap', async () => {
    document.body.innerHTML = `<div>Dense chart</div>`
    const imgMock = mockGlobalImage('load')
    const origCreateElement = document.createElement.bind(document)
    let callIdx = 0
    const widthsSeen: number[] = []
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const el = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = el as HTMLCanvasElement
        c.getContext = vi.fn(() => ({ fillStyle: '', fillRect: vi.fn(), drawImage: vi.fn() }) as unknown as CanvasRenderingContext2D) as unknown as typeof c.getContext
        c.toDataURL = vi.fn(() => {
          widthsSeen.push(c.width)
          callIdx += 1
          // First attempt (scale 1.5) exceeds cap; second attempt (scale 1) fits.
          return callIdx === 1
            ? `data:image/png;base64,${'A'.repeat(200)}`
            : `data:image/png;base64,${PNG_1X1_B64}`
        })
      }
      return el
    }) as typeof document.createElement)

    try {
      const downscaled = await captureFrameSnapshotInDom({
        width: 400,
        scale: 1.5,
        maxBase64Bytes: 150,
        fontsTimeoutMs: 10,
        rafFallbackMs: 10,
      })
      expect(downscaled.png_base64).toBe(PNG_1X1_B64)
      expect(widthsSeen).toEqual([600, 400])

      // Now force every scale step to exceed maxBase64Bytes.
      callIdx = 0
      vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
        const el = origCreateElement(tagName)
        if (tagName.toLowerCase() === 'canvas') {
          const c = el as HTMLCanvasElement
          c.getContext = vi.fn(() => ({ fillStyle: '', fillRect: vi.fn(), drawImage: vi.fn() }) as unknown as CanvasRenderingContext2D) as unknown as typeof c.getContext
          c.toDataURL = vi.fn(() => `data:image/png;base64,${'B'.repeat(500)}`)
        }
        return el
      }) as typeof document.createElement)

      const tooBig = await captureFrameSnapshotInDom({
        width: 400,
        scale: 1.5,
        maxBase64Bytes: 100,
        fontsTimeoutMs: 10,
        rafFallbackMs: 10,
      })
      expect(tooBig.png_base64).toBeUndefined()
      expect(tooBig.error).toContain('exceeds size limit')
    } finally {
      imgMock.restore()
    }
  })

  it('executes the stringified bridge script: enforces window.parent source & nonce, replies with snapshot PNG, and reports errors', async () => {
    document.body.innerHTML = `<div id="live">Bridge Snap</div>`
    const imgMock = mockGlobalImage('load')
    const origCreateElement = document.createElement.bind(document)
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const el = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = el as HTMLCanvasElement
        c.getContext = vi.fn(() => ({ fillStyle: '', fillRect: vi.fn(), drawImage: vi.fn() }) as unknown as CanvasRenderingContext2D) as unknown as typeof c.getContext
        c.toDataURL = vi.fn(() => `data:image/png;base64,${PNG_1X1_B64}`)
      }
      return el
    }) as typeof document.createElement)

    const parentPostMessage = vi.fn()
    const fakeParent = { postMessage: parentPostMessage }
    const otherSource = { postMessage: vi.fn() }
    const messageHandlers: Array<(ev: MessageEvent) => void> = []
    const fakeWin = {
      parent: fakeParent,
      addEventListener: (type: string, fn: (ev: MessageEvent) => void) => {
        if (type === 'message') messageHandlers.push(fn)
      },
      requestAnimationFrame: (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0),
    }

    try {
      const scriptSrc = buildBridgeScriptSource('nonce-bridge-1')
      // Execute the exact stringified bridge script with our sandboxed fake `window` object.
      const runBridge = new Function('window', 'document', scriptSrc)
      runBridge(fakeWin, document)

      expect(messageHandlers.length).toBeGreaterThan(0)
      parentPostMessage.mockClear()

      // 1. Wrong source (not window.parent) MUST be ignored.
      for (const h of messageHandlers) {
        h(
          makeMessageEvent(otherSource, 'null', {
            channel: DECK_BRIDGE_CHANNEL,
            nonce: 'nonce-bridge-1',
            kind: 'snapshot',
            id: 'snap-spoof',
            width: 500,
            scale: 1,
          }),
        )
      }
      await new Promise((r) => setTimeout(r, 30))
      expect(parentPostMessage).not.toHaveBeenCalled()

      // 2. Wrong nonce MUST be ignored.
      for (const h of messageHandlers) {
        h(
          makeMessageEvent(fakeParent, 'null', {
            channel: DECK_BRIDGE_CHANNEL,
            nonce: 'wrong-nonce',
            kind: 'snapshot',
            id: 'snap-wrong-nonce',
            width: 500,
            scale: 1,
          }),
        )
      }
      await new Promise((r) => setTimeout(r, 30))
      expect(parentPostMessage).not.toHaveBeenCalled()

      // 3. Authentic host request -> replies with snapshot PNG shape.
      for (const h of messageHandlers) {
        h(
          makeMessageEvent(fakeParent, 'null', {
            channel: DECK_BRIDGE_CHANNEL,
            nonce: 'nonce-bridge-1',
            kind: 'snapshot',
            id: 'snap-ok-1',
            width: 520,
            scale: 1.5,
            background: '#12100e',
          }),
        )
      }
      await vi.waitFor(() => {
        expect(parentPostMessage).toHaveBeenCalledWith(
          expect.objectContaining({
            channel: DECK_BRIDGE_CHANNEL,
            nonce: 'nonce-bridge-1',
            kind: 'snapshot',
            id: 'snap-ok-1',
            png_base64: PNG_1X1_B64,
            width: 520,
            height: expect.any(Number),
          }),
          '*',
        )
      })

      // 4. Error path: if XMLSerializer throws, bridge posts `{ kind: 'snapshot', id, error }`.
      parentPostMessage.mockClear()
      const origSerializer = globalThis.XMLSerializer
      ;(globalThis as unknown as { XMLSerializer: unknown }).XMLSerializer = class {
        serializeToString() {
          throw new Error('serializer boom')
        }
      }
      try {
        for (const h of messageHandlers) {
          h(
            makeMessageEvent(fakeParent, 'null', {
              channel: DECK_BRIDGE_CHANNEL,
              nonce: 'nonce-bridge-1',
              kind: 'snapshot',
              id: 'snap-err-1',
              width: 520,
              scale: 1,
            }),
          )
        }
        await vi.waitFor(() => {
          expect(parentPostMessage).toHaveBeenCalledWith(
            expect.objectContaining({
              channel: DECK_BRIDGE_CHANNEL,
              nonce: 'nonce-bridge-1',
              kind: 'snapshot',
              id: 'snap-err-1',
              error: expect.stringContaining('serializer boom'),
            }),
            '*',
          )
        })
      } finally {
        ;(globalThis as unknown as { XMLSerializer: typeof XMLSerializer }).XMLSerializer =
          origSerializer
      }
    } finally {
      imgMock.restore()
    }
  })

  it('validates snapshot payloads strictly in parseDeckGuestIntent and enforces source/origin in handleDeckHtmlMessage', () => {
    // Valid PNG response
    expect(
      parseDeckGuestIntent(
        {
          channel: DECK_BRIDGE_CHANNEL,
          nonce: 'n1',
          kind: 'snapshot',
          id: 'snap-1',
          png_base64: PNG_1X1_B64,
          width: 400,
          height: 220,
        },
        'n1',
      ),
    ).toEqual({
      kind: 'snapshot',
      id: 'snap-1',
      png_base64: PNG_1X1_B64,
      width: 400,
      height: 220,
    })

    // Valid SVG fallback response
    expect(
      parseDeckGuestIntent(
        {
          channel: DECK_BRIDGE_CHANNEL,
          nonce: 'n1',
          kind: 'snapshot',
          id: 'snap-2',
          svg: '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
          width: 400,
          height: 220,
        },
        'n1',
      ),
    ).toEqual({
      kind: 'snapshot',
      id: 'snap-2',
      svg: '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
      width: 400,
      height: 220,
    })

    // Valid error response
    expect(
      parseDeckGuestIntent(
        {
          channel: DECK_BRIDGE_CHANNEL,
          nonce: 'n1',
          kind: 'snapshot',
          id: 'snap-3',
          error: 'tainted',
        },
        'n1',
      ),
    ).toEqual({ kind: 'snapshot', id: 'snap-3', error: 'tainted' })

    // Oversized (> 8 MB base64) strictly rejected
    expect(
      parseDeckGuestIntent(
        {
          channel: DECK_BRIDGE_CHANNEL,
          nonce: 'n1',
          kind: 'snapshot',
          id: 'snap-big',
          png_base64: 'A'.repeat(MAX_SNAPSHOT_PNG_BASE64 + 4),
          width: 400,
          height: 220,
        },
        'n1',
      ),
    ).toBeNull()

    // Invalid base64 / non-svg / invalid id rejected
    expect(
      parseDeckGuestIntent(
        {
          channel: DECK_BRIDGE_CHANNEL,
          nonce: 'n1',
          kind: 'snapshot',
          id: 'snap-bad-b64',
          png_base64: 'not valid base64!!!',
          width: 400,
          height: 220,
        },
        'n1',
      ),
    ).toBeNull()
    expect(
      parseDeckGuestIntent(
        {
          channel: DECK_BRIDGE_CHANNEL,
          nonce: 'n1',
          kind: 'snapshot',
          id: 'snap-bad-svg',
          svg: '<script>evil()</script>',
          width: 400,
          height: 220,
        },
        'n1',
      ),
    ).toBeNull()

    // handleDeckHtmlMessage rejects foreign source & non-'null' origin
    const frameWin = { id: 'frame' }
    const otherWin = { id: 'other' }
    const onSnapshot = vi.fn()
    const payload = {
      channel: DECK_BRIDGE_CHANNEL,
      nonce: 'n1',
      kind: 'snapshot',
      id: 'snap-1',
      png_base64: PNG_1X1_B64,
      width: 100,
      height: 100,
    }
    expect(
      handleDeckHtmlMessage(
        { source: otherWin, origin: 'null', data: payload },
        {
          expectedSource: frameWin,
          expectedNonce: 'n1',
          focused: false,
          userActivationActive: false,
          onReady: vi.fn(),
          onSnapshot,
        },
      ),
    ).toBe(false)
    expect(
      handleDeckHtmlMessage(
        { source: frameWin, origin: 'https://evil.example', data: payload },
        {
          expectedSource: frameWin,
          expectedNonce: 'n1',
          focused: false,
          userActivationActive: false,
          onReady: vi.fn(),
          onSnapshot,
        },
      ),
    ).toBe(false)
    expect(
      handleDeckHtmlMessage(
        { source: frameWin, origin: 'null', data: payload },
        {
          expectedSource: frameWin,
          expectedNonce: 'n1',
          focused: false,
          userActivationActive: false,
          onReady: vi.fn(),
          onSnapshot,
        },
      ),
    ).toBe(true)
    expect(onSnapshot).toHaveBeenCalledTimes(1)
  })
})

describe('DeckHtmlSection requestSnapshot host contract', () => {
  let el: HTMLDivElement
  let root: Root

  beforeEach(() => {
    el = document.createElement('div')
    document.body.append(el)
    root = createRoot(el)
    tauriEnv.tauri = false
    tauriEnv.pagePut.mockReset()
    tauriEnv.pageDrop.mockReset()
  })

  afterEach(() => {
    act(() => root.unmount())
    el.remove()
    document.body.innerHTML = ''
    vi.restoreAllMocks()
  })

  it('resolves requestSnapshot on authentic iframe reply, ignores foreign/non-null replies, and honors appearance theme vars', async () => {
    const ref = createRef<DeckHtmlSectionHandle>()
    await act(async () => {
      root.render(
        h(DeckHtmlSection, {
          ref,
          sectionId: 'sec-snap-1',
          title: 'Chart',
          html: '<canvas id="c"></canvas>',
          data: { total: 5 },
          appearance: 'dark',
        }),
      )
    })

    const iframe = el.querySelector('iframe')!
    const srcDoc = iframe.getAttribute('srcdoc') ?? ''
    expect(srcDoc).toContain('--background: #12100e;')
    const nonce = /var NONCE = "([^"]+)"/.exec(srcDoc)![1]!
    const postMessage = vi.fn()
    const fakeWin = { postMessage }
    Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })

    // Mark frame ready first.
    await act(async () => {
      window.dispatchEvent(
        makeMessageEvent(fakeWin, 'null', {
          channel: DECK_BRIDGE_CHANNEL,
          nonce,
          kind: 'ready',
        }),
      )
    })
    postMessage.mockClear()

    const snapPromise = ref.current!.requestSnapshot(640, 1.5, {
      background: '#12100e',
      timeoutMs: 500,
    })

    expect(postMessage).toHaveBeenCalledTimes(1)
    const sent = postMessage.mock.calls[0]![0] as Record<string, unknown>
    expect(sent).toMatchObject({
      channel: DECK_BRIDGE_CHANNEL,
      nonce,
      kind: 'snapshot',
      width: 640,
      scale: 1.5,
      background: '#12100e',
    })
    const snapId = sent.id as string

    // Spoofed source and non-'null' origin MUST be ignored.
    window.dispatchEvent(
      makeMessageEvent({ postMessage: vi.fn() }, 'null', {
        channel: DECK_BRIDGE_CHANNEL,
        nonce,
        kind: 'snapshot',
        id: snapId,
        png_base64: 'U1BPT0Y=',
        width: 640,
        height: 300,
      }),
    )
    window.dispatchEvent(
      makeMessageEvent(fakeWin, 'https://attacker.example', {
        channel: DECK_BRIDGE_CHANNEL,
        nonce,
        kind: 'snapshot',
        id: snapId,
        png_base64: 'U1BPT0Y=',
        width: 640,
        height: 300,
      }),
    )

    // Authentic reply resolves with exact PNG.
    window.dispatchEvent(
      makeMessageEvent(fakeWin, 'null', {
        channel: DECK_BRIDGE_CHANNEL,
        nonce,
        kind: 'snapshot',
        id: snapId,
        png_base64: PNG_1X1_B64,
        width: 640,
        height: 312,
      }),
    )

    await expect(snapPromise).resolves.toEqual({
      png_base64: PNG_1X1_B64,
      width: 640,
      height: 312,
    })
  })

  it('rasterizes host-side SVG fallback when iframe replies with svg markup', async () => {
    const ref = createRef<DeckHtmlSectionHandle>()
    await act(async () => {
      root.render(
        h(DeckHtmlSection, {
          ref,
          sectionId: 'sec-snap-svg',
          title: 'SVG Fallback',
          html: '<p>WebKit</p>',
          data: null,
          appearance: 'light',
        }),
      )
    })

    const iframe = el.querySelector('iframe')!
    const srcDoc = iframe.getAttribute('srcdoc') ?? ''
    expect(srcDoc).toContain('--background: #e8dcc8;')
    const nonce = /var NONCE = "([^"]+)"/.exec(srcDoc)![1]!
    const postMessage = vi.fn()
    const fakeWin = { postMessage }
    Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })

    const imgMock = mockGlobalImage('load')
    const origCreateElement = document.createElement.bind(document)
    const pngBytes = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10])
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const created = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = created as HTMLCanvasElement
        c.getContext = vi.fn(() => ({ drawImage: vi.fn() }) as unknown as CanvasRenderingContext2D) as unknown as typeof c.getContext
        c.toBlob = vi.fn((cb: BlobCallback) => {
          cb({
            arrayBuffer: async () => pngBytes.buffer,
          } as unknown as Blob)
        })
      }
      return created
    }) as typeof document.createElement)

    try {
      const snapPromise = ref.current!.requestSnapshot(400, 1.5, { timeoutMs: 500 })
      const sent = postMessage.mock.calls[0]![0] as Record<string, unknown>
      window.dispatchEvent(
        makeMessageEvent(fakeWin, 'null', {
          channel: DECK_BRIDGE_CHANNEL,
          nonce,
          kind: 'snapshot',
          id: sent.id,
          svg: '<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><foreignObject width="400" height="200"><div xmlns="http://www.w3.org/1999/xhtml">WebKit</div></foreignObject></svg>',
          width: 400,
          height: 200,
        }),
      )
      const res = await snapPromise
      expect(res.width).toBe(400)
      expect(res.height).toBe(200)
      expect(res.png_base64).toBe(btoa(String.fromCharCode(...pngBytes)))
    } finally {
      imgMock.restore()
    }
  })

  it('rejects requestSnapshot on timeout and on explicit iframe error reply', async () => {
    const ref = createRef<DeckHtmlSectionHandle>()
    await act(async () => {
      root.render(
        h(DeckHtmlSection, {
          ref,
          sectionId: 'sec-snap-err',
          title: 'Timeout/Error',
          html: '<p>hi</p>',
          data: null,
        }),
      )
    })

    const iframe = el.querySelector('iframe')!
    const nonce = /var NONCE = "([^"]+)"/.exec(iframe.getAttribute('srcdoc') ?? '')![1]!
    const postMessage = vi.fn()
    const fakeWin = { postMessage }
    Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })

    // 1. Timeout rejection
    await expect(
      ref.current!.requestSnapshot(500, 1.5, { timeoutMs: 35 }),
    ).rejects.toThrow('snapshot timed out')

    // 2. Explicit error rejection
    postMessage.mockClear()
    const errPromise = ref.current!.requestSnapshot(500, 1.5, { timeoutMs: 500 })
    const sent = postMessage.mock.calls[0]![0] as Record<string, unknown>
    window.dispatchEvent(
      makeMessageEvent(fakeWin, 'null', {
        channel: DECK_BRIDGE_CHANNEL,
        nonce,
        kind: 'snapshot',
        id: sent.id,
        error: 'canvas context missing',
      }),
    )
    await expect(errPromise).rejects.toThrow('canvas context missing')
  })
})
