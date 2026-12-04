import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const { instances } = vi.hoisted(() => ({
  instances: [] as FakeRfb[],
}))

class FakeRfb {
  readonly target: HTMLElement
  readonly canvas: HTMLCanvasElement
  readonly log: Array<[string, unknown]> = []
  readonly focus = vi.fn()
  readonly disconnect = vi.fn()
  readonly sendCtrlAltDel = vi.fn()
  readonly sendKey = vi.fn()

  private _listeners = new Map<string, Set<(e: unknown) => void>>()
  private _viewOnly = false
  private _scaleViewport = false
  private _resizeSession = false
  private _showDotCursor = false
  private _clipViewport = false
  private _compressionLevel = 2
  private _qualityLevel = 6
  background = ''
  remoteResizeRequests = 0

  constructor(target: HTMLElement) {
    this.target = target
    this.canvas = document.createElement('canvas')
    this.canvas.width = 1440
    this.canvas.height = 900
    target.appendChild(this.canvas)
    instances.push(this)
  }

  addEventListener(type: string, listener: (e: unknown) => void) {
    let set = this._listeners.get(type)
    if (!set) {
      set = new Set()
      this._listeners.set(type, set)
    }
    set.add(listener)
  }

  removeEventListener(type: string, listener: (e: unknown) => void) {
    this._listeners.get(type)?.delete(listener)
  }

  emit(type: string, detail: unknown = {}) {
    for (const listener of this._listeners.get(type) ?? []) {
      listener({ type, detail })
    }
  }

  get viewOnly() {
    return this._viewOnly
  }
  set viewOnly(v: boolean) {
    this._viewOnly = v
    this.log.push(['viewOnly', v])
  }

  get scaleViewport() {
    return this._scaleViewport
  }
  set scaleViewport(v: boolean) {
    this._scaleViewport = v
    this.log.push(['scaleViewport', v])
  }

  get resizeSession() {
    return this._resizeSession
  }
  set resizeSession(v: boolean) {
    this._resizeSession = v
    this.log.push(['resizeSession', v])
    // Mirror noVNC core/rfb.js `_requestRemoteResize()`: ignored while `_viewOnly` is true.
    if (v && !this._viewOnly) {
      this.remoteResizeRequests += 1
    }
  }

  get showDotCursor() {
    return this._showDotCursor
  }
  set showDotCursor(v: boolean) {
    this._showDotCursor = v
    this.log.push(['showDotCursor', v])
  }

  get clipViewport() {
    return this._clipViewport
  }
  set clipViewport(v: boolean) {
    this._clipViewport = v
    this.log.push(['clipViewport', v])
  }

  get compressionLevel() {
    return this._compressionLevel
  }
  set compressionLevel(v: number) {
    this._compressionLevel = v
    this.log.push(['compressionLevel', v])
  }

  get qualityLevel() {
    return this._qualityLevel
  }
  set qualityLevel(v: number) {
    this._qualityLevel = v
    this.log.push(['qualityLevel', v])
  }
}

vi.mock('@novnc/novnc', () => ({
  default: FakeRfb,
}))

vi.mock('@/store/connection', () => ({
  useConnection: (sel: (s: { client: null }) => unknown) => sel({ client: null }),
}))

import { NodeDesktopView } from '@/components/cloud/NodeDesktop'
import { type FitMode, type RfbAccess, useRfb } from './rfb'

const ACCESS: RfbAccess = { ws_url: 'ws://127.0.0.1:6080', password: 'secret' }

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve()
    await Promise.resolve()
  })
}

function ResizeHarness({ viewOnly, fit, fitMode }: { viewOnly: boolean; fit: boolean; fitMode?: FitMode }) {
  const { box, geometry } = useRfb(ACCESS, viewOnly, fit, fitMode ? { fitMode } : undefined)
  return h('div', null, h('span', { 'data-testid': 'geom' }, geometry), h('div', { ref: box }))
}

describe('useRfb and NodeDesktopView', () => {
  let host: HTMLDivElement
  let root: ReturnType<typeof createRoot>

  beforeEach(() => {
    instances.length = 0
    host = document.createElement('div')
    document.body.appendChild(host)
    root = createRoot(host)
  })

  afterEach(async () => {
    await act(async () => {
      root.unmount()
    })
    host.remove()
  })

  test('NodeDesktopView uses scale mode, enables showDotCursor, and focuses on Take over', async () => {
    await act(async () => {
      root.render(
        h(NodeDesktopView, {
          name: 'sky-do',
          access: { engine: 'sky-do', ws_url: 'ws://127.0.0.1:6080', password: 'secret', geometry: '1440x900' },
        }),
      )
    })
    await flushMicrotasks()

    expect(instances).toHaveLength(1)
    const rfb = instances[0]!
    expect(rfb.scaleViewport).toBe(true)
    expect(rfb.resizeSession).toBe(false)
    expect(rfb.showDotCursor).toBe(true)
    expect(rfb.viewOnly).toBe(true)
    expect(rfb.compressionLevel).toBe(1)
    expect(rfb.qualityLevel).toBe(6)
    expect(rfb.log.some(([k]) => k === 'qualityLevel')).toBe(false)
    expect(rfb.focus).not.toHaveBeenCalled()

    await act(async () => {
      rfb.emit('connect')
    })
    expect(host.textContent).toContain('1440×900')

    // Click "Take over" -> viewOnly=false, scaleViewport stays true, resizeSession stays false, focus() called.
    const takeoverBtn = Array.from(host.querySelectorAll('button')).find((b) => b.textContent?.includes('Take over'))
    expect(takeoverBtn).toBeTruthy()
    await act(async () => {
      takeoverBtn!.click()
    })

    expect(rfb.viewOnly).toBe(false)
    expect(rfb.scaleViewport).toBe(true)
    expect(rfb.resizeSession).toBe(false)
    expect(rfb.showDotCursor).toBe(true)
    expect(rfb.focus).toHaveBeenCalledTimes(1)

    // Toggle "Actual size" -> scaleViewport=false, resizeSession=false, container becomes overflow-auto.
    const fitBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Actual size"]')
    expect(fitBtn).toBeTruthy()
    await act(async () => {
      fitBtn!.click()
    })
    expect(rfb.scaleViewport).toBe(false)
    expect(rfb.resizeSession).toBe(false)
    expect(host.querySelector('.overflow-auto')).not.toBeNull()

    // Click "Hand back" -> viewOnly=true, focus() NOT called again.
    const handBackBtn = Array.from(host.querySelectorAll('button')).find((b) => b.textContent?.includes('Hand back'))
    expect(handBackBtn).toBeTruthy()
    await act(async () => {
      handBackBtn!.click()
    })
    expect(rfb.viewOnly).toBe(true)
    expect(rfb.focus).toHaveBeenCalledTimes(1)
  })

  test('resize mode sets viewOnly before resizeSession and re-requests remote resize on takeover', async () => {
    await act(async () => {
      root.render(h(ResizeHarness, { viewOnly: true, fit: true }))
    })
    await flushMicrotasks()

    expect(instances).toHaveLength(1)
    const rfb = instances[0]!
    expect(rfb.scaleViewport).toBe(false)
    expect(rfb.resizeSession).toBe(true)
    expect(rfb.showDotCursor).toBe(true)
    expect(rfb.viewOnly).toBe(true)
    expect(rfb.compressionLevel).toBe(2)
    expect(rfb.qualityLevel).toBe(6)
    expect(rfb.log.some(([k]) => k === 'compressionLevel')).toBe(false)
    expect(rfb.log.some(([k]) => k === 'qualityLevel')).toBe(false)
    // Because viewOnly was set before resizeSession, noVNC did not send a resize while viewOnly=true.
    expect(rfb.remoteResizeRequests).toBe(0)
    const initViewIdx = rfb.log.findIndex(([k]) => k === 'viewOnly')
    const initResizeIdx = rfb.log.findIndex(([k]) => k === 'resizeSession')
    expect(initViewIdx).toBeGreaterThanOrEqual(0)
    expect(initViewIdx).toBeLessThan(initResizeIdx)

    rfb.log.length = 0

    // Transition viewOnly true -> false with fit=true (Take over).
    await act(async () => {
      root.render(h(ResizeHarness, { viewOnly: false, fit: true }))
    })

    expect(rfb.viewOnly).toBe(false)
    expect(rfb.resizeSession).toBe(true)
    expect(rfb.scaleViewport).toBe(false)
    expect(rfb.showDotCursor).toBe(true)
    expect(rfb.focus).toHaveBeenCalledTimes(1)
    expect(rfb.remoteResizeRequests).toBe(1)
    expect(rfb.compressionLevel).toBe(2)
    expect(rfb.qualityLevel).toBe(6)
    expect(rfb.log.some(([k]) => k === 'compressionLevel' || k === 'qualityLevel')).toBe(false)

    // Verify exact ordering: viewOnly=false -> resizeSession=false -> resizeSession=true.
    const viewFalseIdx = rfb.log.findIndex(([k, v]) => k === 'viewOnly' && v === false)
    const resizeFalseIdx = rfb.log.findIndex(([k, v]) => k === 'resizeSession' && v === false)
    const resizeTrueIdx = rfb.log.findIndex(([k, v]) => k === 'resizeSession' && v === true)
    expect(viewFalseIdx).toBeGreaterThanOrEqual(0)
    expect(resizeFalseIdx).toBeGreaterThan(viewFalseIdx)
    expect(resizeTrueIdx).toBeGreaterThan(resizeFalseIdx)
  })

  test('switching fitMode dynamically from scale to resize resets compressionLevel to noVNC default (2)', async () => {
    await act(async () => {
      root.render(h(ResizeHarness, { viewOnly: false, fit: true, fitMode: 'scale' }))
    })
    await flushMicrotasks()

    expect(instances).toHaveLength(1)
    const rfb = instances[0]!
    expect(rfb.scaleViewport).toBe(true)
    expect(rfb.resizeSession).toBe(false)
    expect(rfb.compressionLevel).toBe(1)
    expect(rfb.qualityLevel).toBe(6)

    rfb.log.length = 0

    await act(async () => {
      root.render(h(ResizeHarness, { viewOnly: false, fit: true, fitMode: 'resize' }))
    })

    expect(rfb.scaleViewport).toBe(false)
    expect(rfb.resizeSession).toBe(true)
    expect(rfb.compressionLevel).toBe(2)
    expect(rfb.qualityLevel).toBe(6)
    expect(rfb.log).toContainEqual(['compressionLevel', 2])

    await act(async () => {
      root.render(h(ResizeHarness, { viewOnly: false, fit: true, fitMode: 'scale' }))
    })

    expect(rfb.scaleViewport).toBe(true)
    expect(rfb.resizeSession).toBe(false)
    expect(rfb.compressionLevel).toBe(1)
  })
})
