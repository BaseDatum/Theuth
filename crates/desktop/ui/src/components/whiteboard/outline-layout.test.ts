import { describe, expect, it } from 'vitest'
import {
  availableGraphRect,
  clampOutlineWidth,
  maxOutlineWidth,
  OUTLINE_WIDTH_DEFAULT,
  OUTLINE_WIDTH_FALLBACK_MAX,
  OUTLINE_WIDTH_MIN,
  OUTLINE_WIDTH_STORAGE_KEY,
  readOutlineWidth,
  viewportToCenterBox,
  writeOutlineWidth,
} from './outline-layout'

function memStorage(initial: Record<string, string> = {}) {
  const map = new Map(Object.entries(initial))
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v)
    },
    raw: map,
  }
}

describe('outline width clamp and persistence', () => {
  it('computes max width as 60% of container width, never below min', () => {
    expect(maxOutlineWidth(1000)).toBe(600)
    expect(maxOutlineWidth(1200)).toBe(720)
    expect(maxOutlineWidth(250)).toBe(OUTLINE_WIDTH_MIN)
    expect(maxOutlineWidth(0)).toBe(OUTLINE_WIDTH_FALLBACK_MAX)
    expect(maxOutlineWidth(undefined)).toBe(OUTLINE_WIDTH_FALLBACK_MAX)
  })

  it('clamps widths between min and container max and handles non-finite inputs', () => {
    expect(clampOutlineWidth(100, 1000)).toBe(OUTLINE_WIDTH_MIN)
    expect(clampOutlineWidth(420.6, 1000)).toBe(421)
    expect(clampOutlineWidth(900, 1000)).toBe(600)
    expect(clampOutlineWidth(Number.NaN, 1000)).toBe(OUTLINE_WIDTH_DEFAULT)
    expect(clampOutlineWidth(Number.POSITIVE_INFINITY, 1000)).toBe(OUTLINE_WIDTH_DEFAULT)
  })

  it('persists and restores widths from storage safely', () => {
    const store = memStorage()
    expect(readOutlineWidth(store, 1200)).toBe(OUTLINE_WIDTH_DEFAULT)

    writeOutlineWidth(440, store)
    expect(store.raw.get(OUTLINE_WIDTH_STORAGE_KEY)).toBe('440')
    expect(readOutlineWidth(store, 1200)).toBe(440)

    // Narrower container clamps the restored width to 60%
    expect(readOutlineWidth(store, 600)).toBe(360)

    // Corrupt or empty stored values fall back to default
    expect(readOutlineWidth(memStorage({ [OUTLINE_WIDTH_STORAGE_KEY]: 'not-a-number' }), 1200)).toBe(OUTLINE_WIDTH_DEFAULT)
    expect(readOutlineWidth(memStorage({ [OUTLINE_WIDTH_STORAGE_KEY]: '' }), 1200)).toBe(OUTLINE_WIDTH_DEFAULT)

    // Throwing storage never crashes
    const broken = {
      getItem() {
        throw new Error('denied')
      },
      setItem() {
        throw new Error('quota')
      },
    }
    expect(readOutlineWidth(broken, 1200)).toBe(OUTLINE_WIDTH_DEFAULT)
    expect(() => writeOutlineWidth(400, broken)).not.toThrow()
  })
})

describe('available graph space and centering', () => {
  it('computes available rect for side-by-side layout (canvas already shifted right of pane)', () => {
    const container = { left: 0, width: 1200, height: 800 }
    const canvas = { left: 420, width: 780, height: 800 }
    expect(availableGraphRect(canvas, 420, container)).toEqual({ offsetLeft: 0, width: 780, height: 800 })
  })

  it('computes available rect for overlapping layout (pane covers left strip of canvas)', () => {
    const container = { left: 0, width: 1200, height: 800 }
    const canvas = { left: 0, width: 1200, height: 800 }
    expect(availableGraphRect(canvas, 420, container)).toEqual({ offsetLeft: 420, width: 780, height: 800 })
  })

  it('centers a node in the visible graph space on the right, recomputing as pane width changes', () => {
    const container = { left: 0, width: 1200, height: 800 }
    const card: [number, number, number, number] = [3000, 2000, 220, 150] // center (3110, 2075)

    // Side-by-side at default 300px: available region is [300, 1200], midpoint 750 (local 450)
    const avail300 = availableGraphRect({ left: 300, width: 900, height: 800 }, 300, container)
    const vp300 = viewportToCenterBox(card, avail300)
    expect(vp300.zoom).toBe(1)
    expect(300 + (3110 * vp300.zoom + vp300.x)).toBeCloseTo(750, 5)
    expect(2075 * vp300.zoom + vp300.y).toBeCloseTo(400, 5)

    // Side-by-side after resizing pane to 520px: available region is [520, 1200], midpoint 860 (local 340)
    const avail520 = availableGraphRect({ left: 520, width: 680, height: 800 }, 520, container)
    const vp520 = viewportToCenterBox(card, avail520)
    expect(vp520.zoom).toBe(1)
    expect(520 + (3110 * vp520.zoom + vp520.x)).toBeCloseTo(860, 5)

    // Overlapping layout at 520px produces the exact same screen midpoint (860)
    const overlap520 = availableGraphRect({ left: 0, width: 1200, height: 800 }, 520, container)
    const vpOverlap = viewportToCenterBox(card, overlap520)
    expect(3110 * vpOverlap.zoom + vpOverlap.x).toBeCloseTo(860, 5)
  })

  it('zooms out large boxes to fit inside the narrowed available width without clipping behind the outline', () => {
    const avail = availableGraphRect({ left: 500, width: 700, height: 800 }, 500, { left: 0, width: 1200, height: 800 })
    const bigFrame: [number, number, number, number] = [0, 0, 1000, 400]
    const vp = viewportToCenterBox(bigFrame, avail, { padding: 0.25, minZoom: 0.1, maxZoom: 1 })
    expect(vp.zoom).toBeCloseTo(700 / (1000 * 1.5), 5)
    // Frame center (500, 200) maps to local x = 350 (screen x = 850, midpoint of [500, 1200])
    expect(500 * vp.zoom + vp.x).toBeCloseTo(350, 5)
    expect(200 * vp.zoom + vp.y).toBeCloseTo(400, 5)
  })
})
