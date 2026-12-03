import { describe, expect, test } from 'vitest'
import {
  DEFAULT_FOV,
  MAX_DISTANCE,
  MAX_PITCH,
  MIN_DISTANCE,
  PRESET_ANGLES,
  TOOLBAR_VIEWS,
  type Bounds3,
  cameraFromPosition,
  cameraPosition,
  fitBounds,
  normalizeViewPreset,
  presetCamera,
} from './camera'

describe('camera presets and spherical math', () => {
  test('all six axis presets place the camera on the expected axis in Y-up coordinates', () => {
    const target = [0, 0, 0] as const
    const d = 10

    const front = cameraPosition({ target, distance: d, ...PRESET_ANGLES.front })
    expect(front[0]).toBeCloseTo(0, 5)
    expect(front[1]).toBeCloseTo(0, 5)
    expect(front[2]).toBeCloseTo(10, 5)

    const back = cameraPosition({ target, distance: d, ...PRESET_ANGLES.back })
    expect(back[0]).toBeCloseTo(0, 5)
    expect(back[1]).toBeCloseTo(0, 5)
    expect(back[2]).toBeCloseTo(-10, 5)

    const right = cameraPosition({ target, distance: d, ...PRESET_ANGLES.right })
    expect(right[0]).toBeCloseTo(10, 5)
    expect(right[1]).toBeCloseTo(0, 5)
    expect(right[2]).toBeCloseTo(0, 5)

    const left = cameraPosition({ target, distance: d, ...PRESET_ANGLES.left })
    expect(left[0]).toBeCloseTo(-10, 5)
    expect(left[1]).toBeCloseTo(0, 5)
    expect(left[2]).toBeCloseTo(0, 5)

    const top = cameraPosition({ target, distance: d, ...PRESET_ANGLES.top })
    expect(top[1]).toBeGreaterThan(9.99)
    expect(Math.hypot(top[0], top[1], top[2])).toBeCloseTo(10, 5)

    const bottom = cameraPosition({ target, distance: d, ...PRESET_ANGLES.bottom })
    expect(bottom[1]).toBeLessThan(-9.99)
    expect(Math.hypot(bottom[0], bottom[1], bottom[2])).toBeCloseTo(10, 5)
  })

  test('iso preset has equal positive X, Y, Z components', () => {
    const pos = cameraPosition({ target: [0, 0, 0], distance: Math.sqrt(3), ...PRESET_ANGLES.iso })
    expect(pos[0]).toBeCloseTo(1, 3)
    expect(pos[1]).toBeCloseTo(1, 3)
    expect(pos[2]).toBeCloseTo(1, 3)
  })

  test('toolbar exposes iso plus all six axis presets', () => {
    const ids = TOOLBAR_VIEWS.map((v) => v.id)
    expect(ids).toEqual(['iso', 'front', 'back', 'left', 'right', 'top', 'bottom'])
  })

  test('cameraPosition and cameraFromPosition round-trip accurately', () => {
    const spec = {
      mode: 'perspective' as const,
      target: [1.5, -2, 3] as const,
      distance: 7.25,
      yaw: 35,
      pitch: 18,
      fov: 42,
    }
    const eye = cameraPosition(spec)
    const recovered = cameraFromPosition(eye, spec.target, spec.fov)
    expect(recovered.distance).toBeCloseTo(spec.distance, 5)
    expect(recovered.yaw).toBeCloseTo(spec.yaw, 5)
    expect(recovered.pitch).toBeCloseTo(spec.pitch, 5)
  })

  test('clamps extreme pitch and distance values', () => {
    const high = cameraPosition({ target: [0, 0, 0], distance: 10, yaw: 0, pitch: 120 })
    const clamped = cameraPosition({ target: [0, 0, 0], distance: 10, yaw: 0, pitch: MAX_PITCH })
    expect(high).toEqual(clamped)

    const tiny = cameraPosition({ target: [0, 0, 0], distance: 0, yaw: 0, pitch: 0 })
    expect(tiny[2]).toBeCloseTo(MIN_DISTANCE, 6)

    const huge = cameraPosition({ target: [0, 0, 0], distance: 1e9, yaw: 0, pitch: 0 })
    expect(huge[2]).toBeCloseTo(MAX_DISTANCE, 3)
  })

  test('normalizeViewPreset accepts known presets case-insensitively and defaults to iso', () => {
    expect(normalizeViewPreset('TOP')).toBe('top')
    expect(normalizeViewPreset(' hero ')).toBe('hero')
    expect(normalizeViewPreset('unknown')).toBe('iso')
    expect(normalizeViewPreset(undefined)).toBe('iso')
  })
})

describe('fitBounds framing math', () => {
  test('centers on the bounding box midpoint and computes bounding sphere radius', () => {
    const bounds: Bounds3 = { min: [-20, 0, -15], max: [20, 4, 15] }
    const framed = fitBounds(bounds, DEFAULT_FOV, 1)
    expect(framed.target).toEqual([0, 2, 0])
    expect(framed.size).toEqual([40, 4, 30])
    expect(framed.radius).toBeCloseTo(0.5 * Math.hypot(40, 4, 30), 6)
    expect(framed.distance).toBeGreaterThan(framed.radius)
    expect(framed.near).toBeGreaterThan(0)
    expect(framed.far).toBeGreaterThan(framed.distance + framed.radius)
  })

  test('pulls back further for narrow portrait viewports to keep horizontal extents in view', () => {
    const bounds: Bounds3 = { min: [-1, -1, -1], max: [1, 1, 1] }
    const square = fitBounds(bounds, 42, 1)
    const portrait = fitBounds(bounds, 42, 0.5)
    const landscape = fitBounds(bounds, 42, 2.0)
    expect(portrait.distance).toBeGreaterThan(square.distance)
    expect(landscape.distance).toBeCloseTo(square.distance, 6)
  })

  test('handles degenerate zero-volume bounds safely', () => {
    const framed = fitBounds({ min: [5, 5, 5], max: [5, 5, 5] })
    expect(framed.target).toEqual([5, 5, 5])
    expect(framed.radius).toBeGreaterThan(0)
    expect(Number.isFinite(framed.distance)).toBe(true)
  })

  test('presetCamera frames the model at the requested view angle', () => {
    const bounds: Bounds3 = { min: [0, 0, 0], max: [10, 10, 10] }
    const cam = presetCamera('right', bounds, 42, 1.5)
    expect(cam.target).toEqual([5, 5, 5])
    expect(cam.yaw).toBe(90)
    expect(cam.pitch).toBe(0)
    expect(cam.fov).toBe(42)
  })
})
