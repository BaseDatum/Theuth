/**
 * Pure two-point distance measurement state and math for the 3D viewer (design 236 §6.2, §13 P2).
 */

import type { Vec3 } from './camera'

export interface MeasureState {
  active: boolean
  a: Vec3 | null
  b: Vec3 | null
}

export interface Measurement {
  a: Vec3
  b: Vec3
  distance: number
  dx: number
  dy: number
  dz: number
  midpoint: Vec3
}

export function initialMeasureState(active = false): MeasureState {
  return { active, a: null, b: null }
}

/**
 * Record a picked 3D surface point.
 * - First pick sets `a`.
 * - Second pick sets `b` (completing a pair).
 * - A third pick starts a new pair at `a` with `b = null`.
 */
export function pushMeasurePoint(state: MeasureState, point: Vec3): MeasureState {
  const clean: Vec3 = [point[0], point[1], point[2]]
  if (!state.a || state.b) {
    return { ...state, a: clean, b: null }
  }
  return { ...state, b: clean }
}

/** Clear picked points while preserving whether measure mode is active. */
export function clearMeasurePoints(state: MeasureState): MeasureState {
  return { ...state, a: null, b: null }
}

/** Euclidean distance, signed axis deltas, and midpoint between `a` and `b`. */
export function computeMeasurement(a: Vec3, b: Vec3): Measurement {
  const dx = b[0] - a[0]
  const dy = b[1] - a[1]
  const dz = b[2] - a[2]
  return {
    a,
    b,
    distance: Math.hypot(dx, dy, dz),
    dx,
    dy,
    dz,
    midpoint: [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5],
  }
}

/** Adaptive human-readable distance formatting for scene/model units. */
export function formatDistance(value: number, unit?: string): string {
  if (!Number.isFinite(value)) return '—'
  const abs = Math.abs(value)
  let formatted: string
  if (abs === 0) formatted = '0'
  else if (abs < 0.01) formatted = value.toFixed(4)
  else if (abs < 1) formatted = value.toFixed(3)
  else if (abs < 100) formatted = value.toFixed(2)
  else formatted = value.toFixed(1)
  return unit ? `${formatted} ${unit}` : formatted
}
