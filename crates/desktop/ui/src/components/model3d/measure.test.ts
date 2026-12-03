import { describe, expect, test } from 'vitest'
import {
  clearMeasurePoints,
  computeMeasurement,
  formatDistance,
  initialMeasureState,
  pushMeasurePoint,
} from './measure'

describe('measure state machine and geometry math', () => {
  test('pushMeasurePoint collects two points and starts a new pair on the third pick', () => {
    let st = initialMeasureState(true)
    expect(st).toEqual({ active: true, a: null, b: null })

    st = pushMeasurePoint(st, [1, 2, 3])
    expect(st).toEqual({ active: true, a: [1, 2, 3], b: null })

    st = pushMeasurePoint(st, [4, 6, 3])
    expect(st).toEqual({ active: true, a: [1, 2, 3], b: [4, 6, 3] })

    st = pushMeasurePoint(st, [10, 0, 0])
    expect(st).toEqual({ active: true, a: [10, 0, 0], b: null })

    st = clearMeasurePoints(st)
    expect(st).toEqual({ active: true, a: null, b: null })
  })

  test('computeMeasurement returns exact Euclidean distance, signed deltas, and midpoint', () => {
    const m = computeMeasurement([1, 2, 3], [4, 6, 3])
    expect(m.distance).toBeCloseTo(5, 8)
    expect(m.dx).toBe(3)
    expect(m.dy).toBe(4)
    expect(m.dz).toBe(0)
    expect(m.midpoint).toEqual([2.5, 4, 3])

    const neg = computeMeasurement([2, 2, 2], [0, -1, 0])
    expect(neg.dx).toBe(-2)
    expect(neg.dy).toBe(-3)
    expect(neg.dz).toBe(-2)
    expect(neg.distance).toBeCloseTo(Math.sqrt(17), 8)
    expect(neg.midpoint).toEqual([1, 0.5, 1])
  })

  test('formatDistance adapts precision cleanly across scales', () => {
    expect(formatDistance(0)).toBe('0')
    expect(formatDistance(0.0025)).toBe('0.0025')
    expect(formatDistance(0.375)).toBe('0.375')
    expect(formatDistance(40.125, 'mm')).toBe('40.13 mm')
    expect(formatDistance(250.44)).toBe('250.4')
    expect(formatDistance(Number.NaN)).toBe('—')
  })
})
