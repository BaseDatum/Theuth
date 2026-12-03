/**
 * Shared camera model and framing math for 3D models and scenes (design 236 §6.2, contract §2).
 * Pure math with zero Three.js runtime dependency so unit tests stay fast and P3 (`Scene3DView`)
 * reuses the exact same spherical camera convention as the Rust renderer.
 *
 * Coordinate system: right-handed Y-up (glTF 2.0 / Three.js default).
 * - `yaw` (degrees, -360..=360): azimuth around +Y; 0° looks from +Z toward origin, +90° from +X.
 * - `pitch` (degrees, -89..=89): elevation from the XZ plane; +89° is top (+Y), -89° is bottom (-Y).
 */

export type Vec3 = readonly [number, number, number]

export type CameraMode = 'perspective' | 'ortho'

export interface CameraSpec {
  mode: CameraMode
  target: Vec3
  distance: number
  yaw: number
  pitch: number
  fov?: number
}

export interface Bounds3 {
  min: Vec3
  max: Vec3
}

export interface FramedBounds {
  target: Vec3
  size: Vec3
  radius: number
  distance: number
  near: number
  far: number
}

/** Six axis presets plus isometric and hero (design 236 §6, contract §7). */
export type ViewPreset = 'iso' | 'front' | 'back' | 'left' | 'right' | 'top' | 'bottom' | 'hero'

/** Toolbar preset order: iso + six axis views. */
export const TOOLBAR_VIEWS: readonly { id: Exclude<ViewPreset, 'hero'>; label: string; short: string }[] = [
  { id: 'iso', label: 'Isometric', short: 'Iso' },
  { id: 'front', label: 'Front (+Z)', short: 'Front' },
  { id: 'back', label: 'Back (−Z)', short: 'Back' },
  { id: 'left', label: 'Left (−X)', short: 'Left' },
  { id: 'right', label: 'Right (+X)', short: 'Right' },
  { id: 'top', label: 'Top (+Y)', short: 'Top' },
  { id: 'bottom', label: 'Bottom (−Y)', short: 'Bot' },
] as const

export const DEFAULT_FOV = 42
export const MIN_DISTANCE = 0.01
export const MAX_DISTANCE = 1e5
export const MAX_PITCH = 89

/** Spherical `(yaw, pitch)` in degrees for each named preset. */
export const PRESET_ANGLES: Record<ViewPreset, { yaw: number; pitch: number }> = {
  iso: { yaw: 45, pitch: 35.264 },
  hero: { yaw: 35, pitch: 18 },
  front: { yaw: 0, pitch: 0 },
  back: { yaw: 180, pitch: 0 },
  right: { yaw: 90, pitch: 0 },
  left: { yaw: -90, pitch: 0 },
  top: { yaw: 0, pitch: 89 },
  bottom: { yaw: 0, pitch: -89 },
}

const DEG_TO_RAD = Math.PI / 180
const RAD_TO_DEG = 180 / Math.PI

export function clamp(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min
  return Math.min(max, Math.max(min, value))
}

/** Parse a loosely typed view string (e.g. from props) into a valid `ViewPreset`. */
export function normalizeViewPreset(view?: string | null): ViewPreset {
  if (!view) return 'iso'
  const lower = view.trim().toLowerCase()
  if (lower in PRESET_ANGLES) return lower as ViewPreset
  return 'iso'
}

/** World-space camera eye position from spherical `CameraSpec`. */
export function cameraPosition(spec: Pick<CameraSpec, 'target' | 'distance' | 'yaw' | 'pitch'>): Vec3 {
  const dist = clamp(spec.distance, MIN_DISTANCE, MAX_DISTANCE)
  const yaw = spec.yaw * DEG_TO_RAD
  const pitch = clamp(spec.pitch, -MAX_PITCH, MAX_PITCH) * DEG_TO_RAD
  const cosP = Math.cos(pitch)
  return [
    spec.target[0] + dist * cosP * Math.sin(yaw),
    spec.target[1] + dist * Math.sin(pitch),
    spec.target[2] + dist * cosP * Math.cos(yaw),
  ]
}

/** Inverse of `cameraPosition`: derive spherical camera parameters from eye and target. */
export function cameraFromPosition(
  position: Vec3,
  target: Vec3,
  fov = DEFAULT_FOV,
  mode: CameraMode = 'perspective',
): CameraSpec {
  const dx = position[0] - target[0]
  const dy = position[1] - target[1]
  const dz = position[2] - target[2]
  const rawDist = Math.hypot(dx, dy, dz)
  const distance = clamp(rawDist, MIN_DISTANCE, MAX_DISTANCE)
  if (rawDist < 1e-9) {
    return { mode, target, distance, yaw: 0, pitch: 0, fov }
  }
  const pitch = clamp(Math.asin(clamp(dy / rawDist, -1, 1)) * RAD_TO_DEG, -MAX_PITCH, MAX_PITCH)
  const yaw = Math.atan2(dx, dz) * RAD_TO_DEG
  return { mode, target, distance, yaw, pitch, fov }
}

/**
 * Compute target, bounding radius, camera distance, and clip planes to frame `bounds`
 * comfortably inside a viewport of `aspect = width / height` at vertical field-of-view `fovDeg`.
 */
export function fitBounds(
  bounds: Bounds3,
  fovDeg = DEFAULT_FOV,
  aspect = 1,
  padding = 1.25,
): FramedBounds {
  const sx = Math.max(0, bounds.max[0] - bounds.min[0])
  const sy = Math.max(0, bounds.max[1] - bounds.min[1])
  const sz = Math.max(0, bounds.max[2] - bounds.min[2])
  const target: Vec3 = [
    (bounds.min[0] + bounds.max[0]) * 0.5,
    (bounds.min[1] + bounds.max[1]) * 0.5,
    (bounds.min[2] + bounds.max[2]) * 0.5,
  ]
  const rawRadius = 0.5 * Math.hypot(sx, sy, sz)
  const radius = Number.isFinite(rawRadius) && rawRadius > 1e-4 ? rawRadius : 0.5

  const fov = clamp(fovDeg, 10, 100)
  const safeAspect = Number.isFinite(aspect) && aspect > 0.05 ? aspect : 1
  const halfV = (fov * DEG_TO_RAD) * 0.5
  const halfH = Math.atan(Math.tan(halfV) * safeAspect)
  const limitingSin = Math.max(Math.sin(Math.min(halfV, halfH)), 1e-4)
  const distance = clamp((radius / limitingSin) * padding, MIN_DISTANCE, MAX_DISTANCE)

  return {
    target,
    size: [sx, sy, sz],
    radius,
    distance,
    near: Math.max(distance / 1000, 1e-4),
    far: Math.max(distance * 100, radius * 200, 1000),
  }
}

/** Build a `CameraSpec` for a named preset framed on `bounds`. */
export function presetCamera(
  view: ViewPreset,
  bounds: Bounds3,
  fov = DEFAULT_FOV,
  aspect = 1,
  padding = 1.25,
): CameraSpec {
  const framed = fitBounds(bounds, fov, aspect, padding)
  const angles = PRESET_ANGLES[view]
  return {
    mode: 'perspective',
    target: framed.target,
    distance: framed.distance,
    yaw: angles.yaw,
    pitch: angles.pitch,
    fov: clamp(fov, 10, 100),
  }
}

/** Default unit bounds used before geometry has loaded. */
export const UNIT_BOUNDS: Bounds3 = {
  min: [-0.5, -0.5, -0.5],
  max: [0.5, 0.5, 0.5],
}
