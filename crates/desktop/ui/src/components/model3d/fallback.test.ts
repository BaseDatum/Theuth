import { afterEach, describe, expect, test, vi } from 'vitest'
import { disposeObject3D, disposeRenderer } from './dispose'
import { MAX_CONTEXT_LOSSES, decideFallback, hasWebGL2, resetWebGL2ProbeCache } from './fallback'

afterEach(() => {
  resetWebGL2ProbeCache()
  vi.unstubAllGlobals()
})

describe('fallback decision logic', () => {
  test('falls back immediately when WebGL2 is unavailable', () => {
    const d = decideFallback({ webgl2Supported: false, contextLossCount: 0 })
    expect(d.fallback).toBe(true)
    expect(d.reason).toBe('no-webgl2')
    expect(d.canRetry).toBe(false)
    expect(d.message).toContain('WebGL2')
  })

  test('stays on WebGL after a single recoverable context loss, falls back after two', () => {
    const once = decideFallback({ webgl2Supported: true, contextLossCount: 1 })
    expect(once.fallback).toBe(false)
    expect(once.reason).toBeNull()

    const twice = decideFallback({ webgl2Supported: true, contextLossCount: MAX_CONTEXT_LOSSES })
    expect(twice.fallback).toBe(true)
    expect(twice.reason).toBe('context-lost')
    expect(twice.canRetry).toBe(true)
  })

  test('propagates load, parse, and external-refs errors with retry policy', () => {
    const loadErr = decideFallback({
      webgl2Supported: true,
      contextLossCount: 0,
      error: { reason: 'load-error', message: 'not connected' },
    })
    expect(loadErr).toEqual({
      fallback: true,
      reason: 'load-error',
      message: 'not connected',
      canRetry: true,
    })

    const extErr = decideFallback({
      webgl2Supported: true,
      contextLossCount: 0,
      error: { reason: 'external-refs', message: 'Self-contained GLB only' },
    })
    expect(extErr.fallback).toBe(true)
    expect(extErr.reason).toBe('external-refs')
    expect(extErr.canRetry).toBe(false)
  })

  test('tailors WebGL2-disabled and context-lost reasons for iOS WKWebView and web', () => {
    const iosNoGl = decideFallback({ webgl2Supported: false, contextLossCount: 0, container: 'ios' })
    expect(iosNoGl.fallback).toBe(true)
    expect(iosNoGl.reason).toBe('no-webgl2')
    expect(iosNoGl.canRetry).toBe(false)
    expect(iosNoGl.message).toContain('iOS WKWebView')

    const iosLost = decideFallback({
      webgl2Supported: true,
      contextLossCount: MAX_CONTEXT_LOSSES,
      container: 'ios',
    })
    expect(iosLost.fallback).toBe(true)
    expect(iosLost.reason).toBe('context-lost')
    expect(iosLost.canRetry).toBe(true)
    expect(iosLost.message).toContain('Low Power Mode')

    const webNoGl = decideFallback({ webgl2Supported: false, contextLossCount: 0, container: 'web' })
    expect(webNoGl.fallback).toBe(true)
    expect(webNoGl.message).toContain('browser')

    vi.stubGlobal('WebGL2RenderingContext', undefined)
    expect(hasWebGL2()).toBe(false)
  })
})

describe('GPU resource disposal', () => {
  test('disposes geometries, materials, and texture maps once per unique object', () => {
    const sharedGeom = { dispose: vi.fn() }
    const sharedTex = { dispose: vi.fn() }
    const normalMap = { dispose: vi.fn() }
    const matA = { dispose: vi.fn(), map: sharedTex, normalMap }
    const matB = { dispose: vi.fn(), map: sharedTex }
    const geomB = { dispose: vi.fn() }

    const children = [
      { geometry: sharedGeom, material: matA },
      { geometry: sharedGeom, material: [matA, matB] },
      { geometry: geomB, material: matB },
    ]
    const root = {
      traverse(cb: (o: (typeof children)[number]) => void) {
        for (const c of children) cb(c)
      },
    }

    disposeObject3D(root)

    expect(sharedGeom.dispose).toHaveBeenCalledTimes(1)
    expect(geomB.dispose).toHaveBeenCalledTimes(1)
    expect(matA.dispose).toHaveBeenCalledTimes(1)
    expect(matB.dispose).toHaveBeenCalledTimes(1)
    expect(sharedTex.dispose).toHaveBeenCalledTimes(1)
    expect(normalMap.dispose).toHaveBeenCalledTimes(1)
  })

  test('disposes WebGL renderer and render lists safely', () => {
    const renderLists = { dispose: vi.fn() }
    const gl = { dispose: vi.fn(), renderLists }
    disposeRenderer(gl)
    expect(renderLists.dispose).toHaveBeenCalledTimes(1)
    expect(gl.dispose).toHaveBeenCalledTimes(1)
  })
})
