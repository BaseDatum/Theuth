/**
 * `.scene3d` data-visualization spec parser/validator, seeded `d3-force-3d` graph layout,
 * Three.js layer builders for all seven layer kinds, camera projection, and GPU lifecycle hook
 * (design 236 §4.2, §6.2, contract §2, §11).
 */

import { forceCenter, forceLink, forceManyBody, forceSimulation } from 'd3-force-3d'
import { useEffect, useMemo } from 'react'
import * as THREE from 'three'
import {
  type Bounds3,
  type CameraSpec,
  DEFAULT_FOV,
  MAX_DISTANCE,
  MAX_PITCH,
  MIN_DISTANCE,
  type Vec3,
  cameraPosition,
  clamp,
} from './camera'
import { disposeObject3D } from './dispose'
import {
  AXIS_COLORS,
  type ColorSpec,
  type ModelTheme,
  RAMP_NAMES,
  type RampName,
  type ValueField,
  formatHex,
  minMaxValues,
  parseHexRgb,
  sampleRampHex,
  sampleRampRgb,
  scalarForPoint,
} from './theme'

// ---------------------------------------------------------------------------
// Contract §2 types (`.scene3d` v1)
// ---------------------------------------------------------------------------

export const SCENE_VERSION = 1

export const SCENE_CAPS = {
  MAX_LAYERS: 8,
  MAX_POINTS: 20_000,
  MAX_SEGMENTS: 20_000,
  MAX_TRIANGLES: 50_000,
  MAX_SURFACE: 256,
  MAX_NODES: 2_000,
  MAX_EDGES: 8_000,
  MAX_BARS: 5_000,
  MAX_LABELS: 200,
  MAX_TITLE_CHARS: 120,
  MAX_CAPTION_CHARS: 400,
  MAX_AXIS_LABEL_CHARS: 40,
  MAX_ITEM_LABEL_CHARS: 120,
  MAX_TICKS: 20,
} as const

/** Fixed PRNG seed shared with Rust `theuth_3d::spec::layout::DEFAULT_LAYOUT_SEED`. */
export const DEFAULT_LAYOUT_SEED = 0x5eed3d01
export const DEFAULT_LAYOUT_ITERATIONS = 120

export interface AxisLabelSpec {
  label: string
}

export interface AxesSpec {
  x?: AxisLabelSpec
  y?: AxisLabelSpec
  z?: AxisLabelSpec
  grid?: boolean
  ticks?: number
}

export interface LegendItemSpec {
  label: string
  color: string
}

export interface LegendSpec {
  items: LegendItemSpec[]
}

export interface PointsLayer {
  kind: 'points'
  points: [number, number, number][]
  color: ColorSpec
  size?: number
  label?: string
  opacity?: number
}

export interface LinesLayer {
  kind: 'lines'
  segments: [[number, number, number], [number, number, number]][]
  color: ColorSpec
  width?: number
  label?: string
  opacity?: number
}

export interface MeshLayer {
  kind: 'mesh'
  vertices: [number, number, number][]
  indices: number[]
  color: ColorSpec
  opacity?: number
  wireframe?: boolean
}

export interface SurfaceLayer {
  kind: 'surface'
  grid: { nx: number; ny: number }
  heights: number[][]
  color: ColorSpec
  opacity?: number
  ramp?: RampName
}

export interface GraphNode {
  id: string
  label?: string
  pos?: [number, number, number]
  size?: number
  color?: string
}

export interface GraphEdge {
  from: string
  to: string
  color?: string
  width?: number
  arrow?: boolean
}

export interface GraphLayer {
  kind: 'graph'
  nodes: GraphNode[]
  edges: GraphEdge[]
}

export interface BarItem {
  x: number
  z: number
  height: number
  color?: string
  label?: string
}

export interface BarsLayer {
  kind: 'bars'
  items: BarItem[]
}

export interface LabelItem {
  text: string
  at: [number, number, number]
}

export interface LabelsLayer {
  kind: 'labels'
  items: LabelItem[]
}

export type Layer =
  | PointsLayer
  | LinesLayer
  | MeshLayer
  | SurfaceLayer
  | GraphLayer
  | BarsLayer
  | LabelsLayer

/** Alias for [`Layer`] used by fence/surface consumers. */
export type SceneLayer = Layer

export interface Scene3d {
  v: number
  title?: string
  camera: CameraSpec
  axes?: AxesSpec
  layers: Layer[]
  legend?: LegendSpec
  caption?: string
}

export type ValidationResult =
  | { ok: true; scene: Scene3d }
  | { ok: false; at: string; msg: string }

const HEX_RE = /^#[0-9a-fA-F]{6}$/
const VALUE_FIELDS = new Set<string>(['x', 'y', 'z', 'height', 'residual'])
// Built on first use, not at module init: `RAMP_NAMES` is an imported const (release chunk order).
let rampsCache: Set<string> | undefined
const ramps = (): Set<string> => (rampsCache ??= new Set<string>(RAMP_NAMES))

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

function isFiniteNum(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v)
}

function checkVec3(v: unknown, at: string): string | null {
  if (!Array.isArray(v) || v.length !== 3) return `${at}: expected [x, y, z]`
  for (let i = 0; i < 3; i++) {
    if (!isFiniteNum(v[i])) return `${at}/${i}: coordinate must be finite`
  }
  return null
}

function checkColor(v: unknown, at: string): { at: string; msg: string } | null {
  if (typeof v === 'string') {
    if (!HEX_RE.test(v)) return { at, msg: `invalid hex colour '${v}' (expected #rrggbb)` }
    return null
  }
  if (isObj(v) && typeof v.by === 'string' && typeof v.ramp === 'string') {
    if (!VALUE_FIELDS.has(v.by)) return { at: `${at}/by`, msg: `unknown value field '${v.by}'` }
    if (!ramps().has(v.ramp)) return { at: `${at}/ramp`, msg: `unknown ramp '${v.ramp}'` }
    return null
  }
  return { at, msg: 'color must be #rrggbb or { by, ramp }' }
}

/**
 * Runtime validator mirroring `theuth_3d::spec::validate` (contract §2, §7).
 * Rejects non-finite numbers, invalid hex strings, unknown layer kinds, and cap violations.
 */
export function validateScene3d(raw: unknown): ValidationResult {
  if (!isObj(raw)) return { ok: false, at: '', msg: 'scene must be a JSON object' }
  if (raw.v !== SCENE_VERSION) {
    return { ok: false, at: '/v', msg: `unsupported scene version ${String(raw.v)} (expected ${SCENE_VERSION})` }
  }
  if (raw.title !== undefined) {
    if (typeof raw.title !== 'string') return { ok: false, at: '/title', msg: 'title must be a string' }
    if ([...raw.title].length > SCENE_CAPS.MAX_TITLE_CHARS) {
      return { ok: false, at: '/title', msg: `title exceeds ${SCENE_CAPS.MAX_TITLE_CHARS} chars` }
    }
  }
  if (raw.caption !== undefined) {
    if (typeof raw.caption !== 'string') return { ok: false, at: '/caption', msg: 'caption must be a string' }
    if ([...raw.caption].length > SCENE_CAPS.MAX_CAPTION_CHARS) {
      return { ok: false, at: '/caption', msg: `caption exceeds ${SCENE_CAPS.MAX_CAPTION_CHARS} chars` }
    }
  }

  // Camera
  if (!isObj(raw.camera)) return { ok: false, at: '/camera', msg: 'camera is required' }
  const cam = raw.camera
  if (cam.mode !== 'perspective' && cam.mode !== 'ortho') {
    return { ok: false, at: '/camera/mode', msg: 'camera mode must be "perspective" or "ortho"' }
  }
  const targetErr = checkVec3(cam.target, '/camera/target')
  if (targetErr) return { ok: false, at: '/camera/target', msg: targetErr }
  for (let i = 0; i < 3; i++) {
    if (Math.abs((cam.target as number[])[i]!) > 1e6) {
      return { ok: false, at: `/camera/target/${i}`, msg: 'camera target coordinate exceeds [-1e6, 1e6]' }
    }
  }
  if (!isFiniteNum(cam.distance) || cam.distance < MIN_DISTANCE || cam.distance > MAX_DISTANCE) {
    return { ok: false, at: '/camera/distance', msg: 'camera distance must be in 0.01..=1e5' }
  }
  if (!isFiniteNum(cam.yaw) || cam.yaw < -360 || cam.yaw > 360) {
    return { ok: false, at: '/camera/yaw', msg: 'camera yaw must be in -360..=360' }
  }
  if (!isFiniteNum(cam.pitch) || cam.pitch < -MAX_PITCH || cam.pitch > MAX_PITCH) {
    return { ok: false, at: '/camera/pitch', msg: 'camera pitch must be in -89..=89' }
  }
  if (cam.fov !== undefined) {
    if (cam.mode !== 'perspective') {
      return { ok: false, at: '/camera/fov', msg: 'fov is only valid for perspective cameras' }
    }
    if (!isFiniteNum(cam.fov) || cam.fov < 10 || cam.fov > 100) {
      return { ok: false, at: '/camera/fov', msg: 'camera fov must be in 10..=100' }
    }
  }

  // Axes
  if (raw.axes !== undefined) {
    if (!isObj(raw.axes)) return { ok: false, at: '/axes', msg: 'axes must be an object' }
    for (const ax of ['x', 'y', 'z'] as const) {
      const a = raw.axes[ax]
      if (a !== undefined) {
        if (!isObj(a) || typeof a.label !== 'string') {
          return { ok: false, at: `/axes/${ax}/label`, msg: 'axis label must be a string' }
        }
        if ([...a.label].length > SCENE_CAPS.MAX_AXIS_LABEL_CHARS) {
          return { ok: false, at: `/axes/${ax}/label`, msg: `axis label exceeds ${SCENE_CAPS.MAX_AXIS_LABEL_CHARS} chars` }
        }
      }
    }
    if (raw.axes.ticks !== undefined) {
      if (!isFiniteNum(raw.axes.ticks) || raw.axes.ticks < 1 || raw.axes.ticks > SCENE_CAPS.MAX_TICKS) {
        return { ok: false, at: '/axes/ticks', msg: `ticks must be in 1..=${SCENE_CAPS.MAX_TICKS}` }
      }
    }
  }

  // Legend
  if (raw.legend !== undefined) {
    if (!isObj(raw.legend) || !Array.isArray(raw.legend.items)) {
      return { ok: false, at: '/legend/items', msg: 'legend.items must be an array' }
    }
    for (let i = 0; i < raw.legend.items.length; i++) {
      const item = raw.legend.items[i]
      if (!isObj(item) || typeof item.label !== 'string' || typeof item.color !== 'string') {
        return { ok: false, at: `/legend/items/${i}`, msg: 'legend item requires label and color' }
      }
      if (!HEX_RE.test(item.color)) {
        return { ok: false, at: `/legend/items/${i}/color`, msg: `invalid hex colour '${item.color}'` }
      }
    }
  }

  // Layers
  if (!Array.isArray(raw.layers) || raw.layers.length === 0) {
    return { ok: false, at: '/layers', msg: 'scene must have at least 1 layer' }
  }
  if (raw.layers.length > SCENE_CAPS.MAX_LAYERS) {
    return { ok: false, at: '/layers', msg: `layer count exceeds MAX_LAYERS (${SCENE_CAPS.MAX_LAYERS})` }
  }

  for (let i = 0; i < raw.layers.length; i++) {
    const l = raw.layers[i]
    const base = `/layers/${i}`
    if (!isObj(l) || typeof l.kind !== 'string') {
      return { ok: false, at: base, msg: 'layer must be an object with kind' }
    }
    if (l.opacity !== undefined && (!isFiniteNum(l.opacity) || l.opacity < 0.05 || l.opacity > 1)) {
      return { ok: false, at: `${base}/opacity`, msg: 'opacity must be in 0.05..=1' }
    }

    switch (l.kind) {
      case 'points': {
        if (!Array.isArray(l.points)) return { ok: false, at: `${base}/points`, msg: 'points must be an array' }
        if (l.points.length > SCENE_CAPS.MAX_POINTS) {
          return { ok: false, at: `${base}/points`, msg: `points exceeds MAX_POINTS (${SCENE_CAPS.MAX_POINTS})` }
        }
        for (let j = 0; j < l.points.length; j++) {
          const e = checkVec3(l.points[j], `${base}/points/${j}`)
          if (e) return { ok: false, at: `${base}/points/${j}`, msg: e }
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return { ok: false, ...ce }
        if (l.size !== undefined && (!isFiniteNum(l.size) || l.size < 1 || l.size > 24)) {
          return { ok: false, at: `${base}/size`, msg: 'point size must be in 1..=24' }
        }
        break
      }
      case 'lines': {
        if (!Array.isArray(l.segments)) return { ok: false, at: `${base}/segments`, msg: 'segments must be an array' }
        if (l.segments.length > SCENE_CAPS.MAX_SEGMENTS) {
          return { ok: false, at: `${base}/segments`, msg: `segments exceeds MAX_SEGMENTS (${SCENE_CAPS.MAX_SEGMENTS})` }
        }
        for (let j = 0; j < l.segments.length; j++) {
          const seg = l.segments[j]
          if (!Array.isArray(seg) || seg.length !== 2) {
            return { ok: false, at: `${base}/segments/${j}`, msg: 'segment must have 2 endpoints' }
          }
          const e0 = checkVec3(seg[0], `${base}/segments/${j}/0`)
          if (e0) return { ok: false, at: `${base}/segments/${j}/0`, msg: e0 }
          const e1 = checkVec3(seg[1], `${base}/segments/${j}/1`)
          if (e1) return { ok: false, at: `${base}/segments/${j}/1`, msg: e1 }
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return { ok: false, ...ce }
        if (l.width !== undefined && (!isFiniteNum(l.width) || l.width < 1 || l.width > 8)) {
          return { ok: false, at: `${base}/width`, msg: 'line width must be in 1..=8' }
        }
        break
      }
      case 'mesh': {
        if (!Array.isArray(l.vertices) || !Array.isArray(l.indices)) {
          return { ok: false, at: base, msg: 'mesh requires vertices and indices arrays' }
        }
        if (l.indices.length % 3 !== 0) {
          return { ok: false, at: `${base}/indices`, msg: 'mesh indices length must be a multiple of 3' }
        }
        if (l.indices.length / 3 > SCENE_CAPS.MAX_TRIANGLES) {
          return { ok: false, at: `${base}/indices`, msg: `mesh exceeds MAX_TRIANGLES (${SCENE_CAPS.MAX_TRIANGLES})` }
        }
        for (let j = 0; j < l.vertices.length; j++) {
          const e = checkVec3(l.vertices[j], `${base}/vertices/${j}`)
          if (e) return { ok: false, at: `${base}/vertices/${j}`, msg: e }
        }
        for (let j = 0; j < l.indices.length; j++) {
          const idx = l.indices[j]
          if (!Number.isInteger(idx) || idx < 0 || idx >= l.vertices.length) {
            return { ok: false, at: `${base}/indices/${j}`, msg: `vertex index ${String(idx)} out of range` }
          }
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return { ok: false, ...ce }
        break
      }
      case 'surface': {
        if (!isObj(l.grid) || !Number.isInteger(l.grid.nx) || !Number.isInteger(l.grid.ny)) {
          return { ok: false, at: `${base}/grid`, msg: 'surface grid requires integer nx and ny' }
        }
        const nx = l.grid.nx as number
        const ny = l.grid.ny as number
        if (nx < 1 || nx > SCENE_CAPS.MAX_SURFACE) {
          return { ok: false, at: `${base}/grid/nx`, msg: `grid.nx must be in 1..=${SCENE_CAPS.MAX_SURFACE}` }
        }
        if (ny < 1 || ny > SCENE_CAPS.MAX_SURFACE) {
          return { ok: false, at: `${base}/grid/ny`, msg: `grid.ny must be in 1..=${SCENE_CAPS.MAX_SURFACE}` }
        }
        if (!Array.isArray(l.heights) || l.heights.length !== nx) {
          return { ok: false, at: `${base}/heights`, msg: `heights row count must match grid.nx (${nx})` }
        }
        for (let r = 0; r < nx; r++) {
          const row = l.heights[r]
          if (!Array.isArray(row) || row.length !== ny) {
            return { ok: false, at: `${base}/heights/${r}`, msg: `heights[${r}] length must match grid.ny (${ny})` }
          }
          for (let c = 0; c < ny; c++) {
            if (!isFiniteNum(row[c])) {
              return { ok: false, at: `${base}/heights/${r}/${c}`, msg: 'surface height must be finite' }
            }
          }
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return { ok: false, ...ce }
        if (l.ramp !== undefined && (typeof l.ramp !== 'string' || !ramps().has(l.ramp))) {
          return { ok: false, at: `${base}/ramp`, msg: `unknown ramp '${String(l.ramp)}'` }
        }
        break
      }
      case 'graph': {
        if (!Array.isArray(l.nodes) || !Array.isArray(l.edges)) {
          return { ok: false, at: base, msg: 'graph requires nodes and edges arrays' }
        }
        if (l.nodes.length > SCENE_CAPS.MAX_NODES) {
          return { ok: false, at: `${base}/nodes`, msg: `nodes exceeds MAX_NODES (${SCENE_CAPS.MAX_NODES})` }
        }
        if (l.edges.length > SCENE_CAPS.MAX_EDGES) {
          return { ok: false, at: `${base}/edges`, msg: `edges exceeds MAX_EDGES (${SCENE_CAPS.MAX_EDGES})` }
        }
        const ids = new Set<string>()
        for (let j = 0; j < l.nodes.length; j++) {
          const n = l.nodes[j]
          if (!isObj(n) || typeof n.id !== 'string' || n.id.length === 0) {
            return { ok: false, at: `${base}/nodes/${j}/id`, msg: 'graph node id must be non-empty' }
          }
          if (ids.has(n.id)) {
            return { ok: false, at: `${base}/nodes/${j}/id`, msg: `duplicate graph node id '${n.id}'` }
          }
          ids.add(n.id)
          if (n.pos !== undefined) {
            const e = checkVec3(n.pos, `${base}/nodes/${j}/pos`)
            if (e) return { ok: false, at: `${base}/nodes/${j}/pos`, msg: e }
          }
          if (n.color !== undefined && (typeof n.color !== 'string' || !HEX_RE.test(n.color))) {
            return { ok: false, at: `${base}/nodes/${j}/color`, msg: `invalid hex colour '${String(n.color)}'` }
          }
        }
        for (let j = 0; j < l.edges.length; j++) {
          const e = l.edges[j]
          if (!isObj(e) || typeof e.from !== 'string' || typeof e.to !== 'string') {
            return { ok: false, at: `${base}/edges/${j}`, msg: 'graph edge requires from and to' }
          }
          if (!ids.has(e.from)) {
            return { ok: false, at: `${base}/edges/${j}/from`, msg: `edge references unknown node '${e.from}'` }
          }
          if (!ids.has(e.to)) {
            return { ok: false, at: `${base}/edges/${j}/to`, msg: `edge references unknown node '${e.to}'` }
          }
          if (e.color !== undefined && (typeof e.color !== 'string' || !HEX_RE.test(e.color))) {
            return { ok: false, at: `${base}/edges/${j}/color`, msg: `invalid hex colour '${String(e.color)}'` }
          }
        }
        break
      }
      case 'bars': {
        if (!Array.isArray(l.items)) return { ok: false, at: `${base}/items`, msg: 'bars.items must be an array' }
        if (l.items.length > SCENE_CAPS.MAX_BARS) {
          return { ok: false, at: `${base}/items`, msg: `bars exceeds MAX_BARS (${SCENE_CAPS.MAX_BARS})` }
        }
        for (let j = 0; j < l.items.length; j++) {
          const b = l.items[j]
          if (!isObj(b) || !isFiniteNum(b.x) || !isFiniteNum(b.z) || !isFiniteNum(b.height)) {
            return { ok: false, at: `${base}/items/${j}`, msg: 'bar item requires finite x, z, height' }
          }
          if (b.color !== undefined && (typeof b.color !== 'string' || !HEX_RE.test(b.color))) {
            return { ok: false, at: `${base}/items/${j}/color`, msg: `invalid hex colour '${String(b.color)}'` }
          }
        }
        break
      }
      case 'labels': {
        if (!Array.isArray(l.items)) return { ok: false, at: `${base}/items`, msg: 'labels.items must be an array' }
        if (l.items.length > SCENE_CAPS.MAX_LABELS) {
          return { ok: false, at: `${base}/items`, msg: `labels exceeds MAX_LABELS (${SCENE_CAPS.MAX_LABELS})` }
        }
        for (let j = 0; j < l.items.length; j++) {
          const item = l.items[j]
          if (!isObj(item) || typeof item.text !== 'string' || item.text.length === 0) {
            return { ok: false, at: `${base}/items/${j}/text`, msg: 'label text must be non-empty' }
          }
          const e = checkVec3(item.at, `${base}/items/${j}/at`)
          if (e) return { ok: false, at: `${base}/items/${j}/at`, msg: e }
        }
        break
      }
      default:
        return { ok: false, at: `${base}/kind`, msg: `unknown layer kind '${l.kind}'` }
    }
  }

  return { ok: true, scene: raw as unknown as Scene3d }
}

// ---------------------------------------------------------------------------
// Shared geometry & camera projection helpers (exact mirror of Rust `camera_math.rs`)
// ---------------------------------------------------------------------------

/** Mulberry32 deterministic PRNG matching Rust `theuth_3d::spec::layout::Mulberry32`. */
export function mulberry32(seed: number): () => number {
  let state = seed >>> 0
  return () => {
    state = (state + 0x6d2b79f5) >>> 0
    let t = state
    t = Math.imul(t ^ (t >>> 15), t | 1) >>> 0
    t = (t ^ (t + (Math.imul(t ^ (t >>> 7), t | 61) >>> 0))) >>> 0
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

/** Orthographic half-height at the target plane (mirrors Rust `camera_math::ortho_half_height`). */
export function orthoHalfHeight(cam: Pick<CameraSpec, 'distance'>): number {
  const dist = clamp(cam.distance, MIN_DISTANCE, MAX_DISTANCE)
  return dist * Math.tan(((DEFAULT_FOV * Math.PI) / 180) * 0.5)
}

/** Map surface grid `(ix, iz)` on an `(nx, ny)` grid into world XZ in `[-1, 1]` (mirrors Rust). */
export function surfaceGridXZ(ix: number, iz: number, nx: number, ny: number): readonly [number, number] {
  const x = nx > 1 ? (ix / (nx - 1)) * 2 - 1 : 0
  const z = ny > 1 ? (iz / (ny - 1)) * 2 - 1 : 0
  return [x, z]
}

/** Deterministic bar footprint width (mirrors Rust `camera_math::bar_footprint_width`). */
export function barFootprintWidth(items: readonly BarItem[]): number {
  if (items.length <= 1) return 0.4
  let minDist = Number.POSITIVE_INFINITY
  const sampleN = Math.min(items.length, 256)
  for (let i = 0; i < sampleN; i++) {
    for (let j = i + 1; j < sampleN; j++) {
      const dx = items[i]!.x - items[j]!.x
      const dz = items[i]!.z - items[j]!.z
      const d = Math.hypot(dx, dz)
      if (d > 1e-5 && d < minDist) minDist = d
    }
  }
  return Number.isFinite(minDist) ? clamp(minDist * 0.65, 0.05, 1.5) : 0.4
}

/** World-space graph node sphere radius (mirrors Rust `camera_math::graph_node_radius`). */
export function graphNodeRadius(size?: number): number {
  return clamp(0.09 * (size ?? 1.0), 0.01, 2.0)
}

/**
 * Project a world-space point into top-left viewport pixel coordinates `[px, py]` using Three.js's
 * own `PerspectiveCamera` / `OrthographicCamera`, matching Rust `camera_math::project_world_to_pixel`.
 */
export function projectWorldToPixel(
  world: Vec3,
  camSpec: CameraSpec,
  width: number,
  height: number,
): readonly [number, number] | null {
  const safeAspect = height > 0 ? width / height : 1
  const dist = clamp(camSpec.distance, MIN_DISTANCE, MAX_DISTANCE)
  const near = Math.max(dist / 1000, 1e-4)
  const far = Math.max(dist * 100, 1000)
  const eye = cameraPosition(camSpec)

  let cam: THREE.Camera
  if (camSpec.mode === 'ortho') {
    const halfH = Math.max(orthoHalfHeight(camSpec), 1e-6)
    const halfW = halfH * safeAspect
    cam = new THREE.OrthographicCamera(-halfW, halfW, halfH, -halfH, near, far)
  } else {
    const fov = clamp(camSpec.fov ?? DEFAULT_FOV, 10, 100)
    cam = new THREE.PerspectiveCamera(fov, safeAspect, near, far)
  }

  cam.position.set(eye[0], eye[1], eye[2])
  cam.up.set(0, 1, 0)
  cam.lookAt(camSpec.target[0], camSpec.target[1], camSpec.target[2])
  cam.updateMatrixWorld(true)
  if (cam instanceof THREE.PerspectiveCamera || cam instanceof THREE.OrthographicCamera) {
    cam.updateProjectionMatrix()
  }

  const v = new THREE.Vector4(world[0], world[1], world[2], 1)
  v.applyMatrix4(cam.matrixWorldInverse)
  v.applyMatrix4(cam.projectionMatrix)
  if (v.w <= 1e-6) return null

  const ndcX = v.x / v.w
  const ndcY = v.y / v.w
  const px = (ndcX * 0.5 + 0.5) * width
  const py = (0.5 - ndcY * 0.5) * height
  return [px, py]
}

// ---------------------------------------------------------------------------
// Deterministic seeded 3D graph layout via `d3-force-3d` (design O2)
// ---------------------------------------------------------------------------

interface SimNode {
  id: string
  x: number
  y: number
  z: number
  fx?: number | null
  fy?: number | null
  fz?: number | null
}

/**
 * Resolve any missing `node.pos` in a `GraphLayer` deterministically using `d3-force-3d`
 * seeded with `DEFAULT_LAYOUT_SEED`. Nodes with explicit `pos` stay pinned.
 */
export function layoutGraph3d(layer: GraphLayer): GraphLayer {
  const n = layer.nodes.length
  if (n === 0 || layer.nodes.every((node) => node.pos !== undefined)) {
    return layer
  }

  const rng = mulberry32(DEFAULT_LAYOUT_SEED)
  const goldenAngle = Math.PI * (3 - Math.sqrt(5))
  const baseRadius = Math.max(Math.cbrt(n), 1) * 0.85

  const simNodes: SimNode[] = layer.nodes.map((node, i) => {
    if (node.pos) {
      return {
        id: node.id,
        x: node.pos[0],
        y: node.pos[1],
        z: node.pos[2],
        fx: node.pos[0],
        fy: node.pos[1],
        fz: node.pos[2],
      }
    }
    const u = n > 1 ? 1 - 2 * ((i + 0.5) / n) : 0
    const rXy = Math.sqrt(Math.max(0, 1 - u * u))
    const theta = goldenAngle * i + (rng() - 0.5) * 0.25
    const rad = baseRadius * (0.75 + 0.5 * rng())
    return {
      id: node.id,
      x: rad * rXy * Math.cos(theta),
      y: rad * u,
      z: rad * rXy * Math.sin(theta),
    }
  })

  const simLinks = layer.edges.map((e) => ({ source: e.from, target: e.to }))

  const sim = forceSimulation<SimNode>(simNodes, 3)
    .randomSource(rng)
    .force(
      'link',
      forceLink<SimNode, { source: string; target: string }>(simLinks)
        .id((d) => d.id)
        .distance(0.9)
        .strength(0.35),
    )
    .force('charge', forceManyBody<SimNode>().strength(-0.6))
    .force('center', forceCenter<SimNode>(0, 0, 0).strength(0.1))
    .stop()

  sim.tick(DEFAULT_LAYOUT_ITERATIONS)

  const resolvedNodes: GraphNode[] = layer.nodes.map((node, i) => {
    if (node.pos) return node
    const s = simNodes[i]!
    return {
      ...node,
      pos: [
        Number.isFinite(s.x) ? s.x : 0,
        Number.isFinite(s.y) ? s.y : 0,
        Number.isFinite(s.z) ? s.z : 0,
      ],
    }
  })

  return {
    ...layer,
    nodes: resolvedNodes,
  }
}

/** Return a copy of `scene` with every `graph` layer guaranteed to have `pos` on all nodes. */
export function resolveSceneGraphs(scene: Scene3d): Scene3d {
  let changed = false
  const layers = scene.layers.map((l) => {
    if (l.kind !== 'graph') return l
    const next = layoutGraph3d(l)
    if (next !== l) changed = true
    return next
  })
  return changed ? { ...scene, layers } : scene
}

/** Compute the world-space axis-aligned bounding box of `scene` (mirrors Rust `scene_bounds`). */
export function computeSceneBounds(scene: Scene3d): Bounds3 {
  let minX = Number.POSITIVE_INFINITY
  let minY = Number.POSITIVE_INFINITY
  let minZ = Number.POSITIVE_INFINITY
  let maxX = Number.NEGATIVE_INFINITY
  let maxY = Number.NEGATIVE_INFINITY
  let maxZ = Number.NEGATIVE_INFINITY

  const include = (x: number, y: number, z: number) => {
    if (!Number.isFinite(x) || !Number.isFinite(y) || !Number.isFinite(z)) return
    if (x < minX) minX = x
    if (y < minY) minY = y
    if (z < minZ) minZ = z
    if (x > maxX) maxX = x
    if (y > maxY) maxY = y
    if (z > maxZ) maxZ = z
  }

  for (const layer of scene.layers) {
    switch (layer.kind) {
      case 'points':
        for (const p of layer.points) include(p[0], p[1], p[2])
        break
      case 'lines':
        for (const s of layer.segments) {
          include(s[0][0], s[0][1], s[0][2])
          include(s[1][0], s[1][1], s[1][2])
        }
        break
      case 'mesh':
        for (const v of layer.vertices) include(v[0], v[1], v[2])
        break
      case 'surface': {
        const { nx, ny } = layer.grid
        for (let ix = 0; ix < nx; ix++) {
          const row = layer.heights[ix]!
          for (let iz = 0; iz < ny; iz++) {
            const [x, z] = surfaceGridXZ(ix, iz, nx, ny)
            include(x, row[iz]!, z)
          }
        }
        break
      }
      case 'graph':
        for (const n of layer.nodes) {
          if (!n.pos) continue
          const r = graphNodeRadius(n.size)
          include(n.pos[0] - r, n.pos[1] - r, n.pos[2] - r)
          include(n.pos[0] + r, n.pos[1] + r, n.pos[2] + r)
        }
        break
      case 'bars': {
        const half = barFootprintWidth(layer.items) * 0.5
        for (const b of layer.items) {
          include(b.x - half, Math.min(0, b.height), b.z - half)
          include(b.x + half, Math.max(0, b.height), b.z + half)
        }
        break
      }
      case 'labels':
        for (const item of layer.items) include(item.at[0], item.at[1], item.at[2])
        break
    }
  }

  if (minX > maxX || minY > maxY || minZ > maxZ) {
    return { min: [-1, -1, -1], max: [1, 1, 1] }
  }
  return { min: [minX, minY, minZ], max: [maxX, maxY, maxZ] }
}

// ---------------------------------------------------------------------------
// Overlay & picking metadata
// ---------------------------------------------------------------------------

export interface AnchoredLabel {
  text: string
  at: Vec3
  color?: string
}

export interface ColorbarInfo {
  ramp: RampName
  field: ValueField
  min: number
  max: number
}

export interface AxisTick {
  axis: 'x' | 'y' | 'z'
  value: number
  text: string
  at: Vec3
}

export interface AxisTitle {
  axis: 'x' | 'y' | 'z'
  label: string
  color: string
  at: Vec3
}

export interface PickInfo {
  title: string
  detail: string
  world: Vec3
  color?: string
}

export interface BuiltScene {
  resolved: Scene3d
  group: THREE.Group
  axesGroup: THREE.Group | null
  bounds: Bounds3
  anchoredLabels: AnchoredLabel[]
  axisTicks: AxisTick[]
  axisTitles: AxisTitle[]
  legendItems: LegendItemSpec[]
  colorbar: ColorbarInfo | null
  summary: string
}

export function formatTickValue(v: number): string {
  if (Math.abs(v) < 1e-9) return '0'
  if (Math.abs(v) >= 1000 || Math.abs(v) < 0.01) return v.toExponential(1)
  if (Math.abs(v - Math.round(v)) < 1e-6) return String(Math.round(v))
  return v.toFixed(2).replace(/0+$/, '').replace(/\.$/, '')
}

function resolvePointColorArray(
  points: readonly [number, number, number][],
  color: ColorSpec,
): Float32Array {
  const out = new Float32Array(points.length * 3)
  if (typeof color === 'string') {
    const rgb = parseHexRgb(color) ?? [127, 178, 255]
    const c = new THREE.Color().setRGB(rgb[0] / 255, rgb[1] / 255, rgb[2] / 255, THREE.SRGBColorSpace)
    for (let i = 0; i < points.length; i++) {
      out[i * 3] = c.r
      out[i * 3 + 1] = c.g
      out[i * 3 + 2] = c.b
    }
    return out
  }

  const scalars = points.map((p) => scalarForPoint(p, color.by))
  const [lo, hi] = minMaxValues(scalars)
  const span = hi - lo
  const tmp = new THREE.Color()
  for (let i = 0; i < points.length; i++) {
    const t = Math.abs(span) > 1e-12 ? (scalars[i]! - lo) / span : 0.5
    const rgb = sampleRampRgb(color.ramp, t)
    tmp.setRGB(rgb[0] / 255, rgb[1] / 255, rgb[2] / 255, THREE.SRGBColorSpace)
    out[i * 3] = tmp.r
    out[i * 3 + 1] = tmp.g
    out[i * 3 + 2] = tmp.b
  }
  return out
}

function hexToThreeColor(hex: string, fallback: string): THREE.Color {
  const rgb = parseHexRgb(hex) ?? parseHexRgb(fallback) ?? [127, 178, 255]
  return new THREE.Color().setRGB(rgb[0] / 255, rgb[1] / 255, rgb[2] / 255, THREE.SRGBColorSpace)
}

export function extractLegendItems(scene: Scene3d): LegendItemSpec[] {
  if (scene.legend && scene.legend.items.length > 0) {
    return scene.legend.items
  }
  const items: LegendItemSpec[] = []
  for (const layer of scene.layers) {
    if ((layer.kind === 'points' || layer.kind === 'lines') && layer.label) {
      const col =
        typeof layer.color === 'string'
          ? layer.color
          : sampleRampHex(layer.color.ramp, 0.7)
      items.push({ label: layer.label, color: col })
    }
  }
  return items
}

export function extractColorbarInfo(scene: Scene3d): ColorbarInfo | null {
  for (const layer of scene.layers) {
    if (layer.kind === 'points' && typeof layer.color !== 'string') {
      const vals = layer.points.map((p) => scalarForPoint(p, (layer.color as { by: ValueField }).by))
      const [min, max] = minMaxValues(vals)
      return { ramp: layer.color.ramp, field: layer.color.by, min, max }
    }
    if (layer.kind === 'lines' && typeof layer.color !== 'string') {
      const field = layer.color.by
      const vals: number[] = []
      for (const s of layer.segments) {
        vals.push(scalarForPoint(s[0], field), scalarForPoint(s[1], field))
      }
      const [min, max] = minMaxValues(vals)
      return { ramp: layer.color.ramp, field, min, max }
    }
    if (layer.kind === 'mesh' && typeof layer.color !== 'string') {
      const field = layer.color.by
      const vals = layer.vertices.map((p) => scalarForPoint(p, field))
      const [min, max] = minMaxValues(vals)
      return { ramp: layer.color.ramp, field, min, max }
    }
    if (layer.kind === 'surface') {
      if (layer.ramp) {
        const vals = layer.heights.flat()
        const [min, max] = minMaxValues(vals)
        return { ramp: layer.ramp, field: 'height', min, max }
      }
      if (typeof layer.color !== 'string') {
        const field = layer.color.by
        const { nx, ny } = layer.grid
        const vals: number[] = []
        for (let ix = 0; ix < nx; ix++) {
          for (let iz = 0; iz < ny; iz++) {
            const [x, z] = surfaceGridXZ(ix, iz, nx, ny)
            vals.push(scalarForPoint([x, layer.heights[ix]![iz]!, z], field))
          }
        }
        const [min, max] = minMaxValues(vals)
        return { ramp: layer.color.ramp, field, min, max }
      }
    }
  }
  return null
}

export function computeSceneSummary(scene: Scene3d): string {
  const parts = scene.layers.map((l) => {
    switch (l.kind) {
      case 'points':
        return `${l.points.length} points`
      case 'lines':
        return `${l.segments.length} segments`
      case 'mesh':
        return `${Math.floor(l.indices.length / 3)} triangles`
      case 'surface':
        return `${l.grid.nx}×${l.grid.ny} surface`
      case 'graph':
        return `${l.nodes.length} nodes / ${l.edges.length} edges`
      case 'bars':
        return `${l.items.length} bars`
      case 'labels':
        return `${l.items.length} labels`
    }
  })
  const prefix = scene.title ? `${scene.title}: ` : ''
  return `${prefix}${scene.layers.length} layer${scene.layers.length === 1 ? '' : 's'} (${parts.join(', ')})`
}

// ---------------------------------------------------------------------------
// Three.js scene builders (all 7 layer kinds + axes)
// ---------------------------------------------------------------------------

function buildPointsObject(layer: PointsLayer, layerIdx: number): THREE.Points {
  const geom = new THREE.BufferGeometry()
  const pos = new Float32Array(layer.points.length * 3)
  for (let i = 0; i < layer.points.length; i++) {
    const p = layer.points[i]!
    pos[i * 3] = p[0]
    pos[i * 3 + 1] = p[1]
    pos[i * 3 + 2] = p[2]
  }
  geom.setAttribute('position', new THREE.BufferAttribute(pos, 3))
  geom.setAttribute('color', new THREE.BufferAttribute(resolvePointColorArray(layer.points, layer.color), 3))
  geom.computeBoundingSphere()

  const opacity = layer.opacity ?? 1
  const mat = new THREE.PointsMaterial({
    size: clamp(layer.size ?? 3, 1, 24) * 1.4,
    sizeAttenuation: false,
    vertexColors: true,
    transparent: opacity < 0.99,
    opacity,
  })
  const pts = new THREE.Points(geom, mat)
  pts.name = `layer-${layerIdx}-points`
  pts.userData = {
    pickKind: 'points',
    layerLabel: layer.label ?? 'Point',
    points: layer.points,
    colorSpec: layer.color,
  }
  return pts
}

function buildLinesObject(layer: LinesLayer, layerIdx: number): THREE.LineSegments {
  const geom = new THREE.BufferGeometry()
  const count = layer.segments.length
  const pos = new Float32Array(count * 6)
  const mids: [number, number, number][] = new Array(count)
  for (let i = 0; i < count; i++) {
    const [a, b] = layer.segments[i]!
    pos[i * 6] = a[0]
    pos[i * 6 + 1] = a[1]
    pos[i * 6 + 2] = a[2]
    pos[i * 6 + 3] = b[0]
    pos[i * 6 + 4] = b[1]
    pos[i * 6 + 5] = b[2]
    mids[i] = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5]
  }
  const midColors = resolvePointColorArray(mids, layer.color)
  const col = new Float32Array(count * 6)
  for (let i = 0; i < count; i++) {
    const r = midColors[i * 3]!
    const g = midColors[i * 3 + 1]!
    const b = midColors[i * 3 + 2]!
    col[i * 6] = r
    col[i * 6 + 1] = g
    col[i * 6 + 2] = b
    col[i * 6 + 3] = r
    col[i * 6 + 4] = g
    col[i * 6 + 5] = b
  }
  geom.setAttribute('position', new THREE.BufferAttribute(pos, 3))
  geom.setAttribute('color', new THREE.BufferAttribute(col, 3))
  geom.computeBoundingSphere()

  const opacity = layer.opacity ?? 1
  const mat = new THREE.LineBasicMaterial({
    vertexColors: true,
    transparent: opacity < 0.99,
    opacity,
    linewidth: clamp(layer.width ?? 2, 1, 8),
  })
  const lines = new THREE.LineSegments(geom, mat)
  lines.name = `layer-${layerIdx}-lines`
  lines.userData = {
    pickKind: 'lines',
    layerLabel: layer.label ?? 'Segment',
    segments: layer.segments,
  }
  return lines
}

function buildMeshObject(layer: MeshLayer, layerIdx: number): THREE.Mesh {
  const geom = new THREE.BufferGeometry()
  const pos = new Float32Array(layer.vertices.length * 3)
  for (let i = 0; i < layer.vertices.length; i++) {
    const v = layer.vertices[i]!
    pos[i * 3] = v[0]
    pos[i * 3 + 1] = v[1]
    pos[i * 3 + 2] = v[2]
  }
  geom.setAttribute('position', new THREE.BufferAttribute(pos, 3))
  geom.setAttribute('color', new THREE.BufferAttribute(resolvePointColorArray(layer.vertices, layer.color), 3))
  geom.setIndex(layer.indices)
  geom.computeVertexNormals()
  geom.computeBoundingSphere()

  const opacity = layer.opacity ?? 1
  const mat = new THREE.MeshStandardMaterial({
    vertexColors: true,
    roughness: 0.55,
    metalness: 0.08,
    side: THREE.DoubleSide,
    wireframe: Boolean(layer.wireframe),
    transparent: opacity < 0.99,
    opacity,
    depthWrite: opacity >= 0.99,
  })
  const mesh = new THREE.Mesh(geom, mat)
  mesh.name = `layer-${layerIdx}-mesh`
  mesh.userData = {
    pickKind: 'mesh',
    layerLabel: 'Mesh',
    triangles: Math.floor(layer.indices.length / 3),
  }
  return mesh
}

function buildSurfaceObject(layer: SurfaceLayer, layerIdx: number): THREE.Mesh | null {
  const { nx, ny } = layer.grid
  if (nx < 2 || ny < 2) return null

  const positions: [number, number, number][] = []
  const posArr = new Float32Array(nx * ny * 3)
  for (let ix = 0; ix < nx; ix++) {
    const row = layer.heights[ix]!
    for (let iz = 0; iz < ny; iz++) {
      const [x, z] = surfaceGridXZ(ix, iz, nx, ny)
      const h = row[iz]!
      const idx = ix * ny + iz
      positions.push([x, h, z])
      posArr[idx * 3] = x
      posArr[idx * 3 + 1] = h
      posArr[idx * 3 + 2] = z
    }
  }

  const colorSpec: ColorSpec = layer.ramp
    ? { by: 'height', ramp: layer.ramp }
    : layer.color
  const colArr = resolvePointColorArray(positions, colorSpec)

  const indices: number[] = []
  for (let ix = 0; ix < nx - 1; ix++) {
    for (let iz = 0; iz < ny - 1; iz++) {
      const i00 = ix * ny + iz
      const i10 = (ix + 1) * ny + iz
      const i01 = ix * ny + (iz + 1)
      const i11 = (ix + 1) * ny + (iz + 1)
      indices.push(i00, i01, i11, i00, i11, i10)
    }
  }

  const geom = new THREE.BufferGeometry()
  geom.setAttribute('position', new THREE.BufferAttribute(posArr, 3))
  geom.setAttribute('color', new THREE.BufferAttribute(colArr, 3))
  geom.setIndex(indices)
  geom.computeVertexNormals()
  geom.computeBoundingSphere()

  const opacity = layer.opacity ?? 1
  const mat = new THREE.MeshStandardMaterial({
    vertexColors: true,
    roughness: 0.5,
    metalness: 0.05,
    side: THREE.DoubleSide,
    transparent: opacity < 0.99,
    opacity,
    depthWrite: opacity >= 0.99,
  })
  const mesh = new THREE.Mesh(geom, mat)
  mesh.name = `layer-${layerIdx}-surface`
  mesh.userData = {
    pickKind: 'surface',
    layerLabel: `Surface (${nx}×${ny})`,
  }
  return mesh
}

function buildGraphGroup(layer: GraphLayer, layerIdx: number, theme: ModelTheme): THREE.Group {
  const group = new THREE.Group()
  group.name = `layer-${layerIdx}-graph`

  const nodePos = new Map<string, THREE.Vector3>()
  const nodeRad = new Map<string, number>()

  if (layer.nodes.length > 0) {
    const sphereGeom = new THREE.SphereGeometry(1, 14, 10)
    const sphereMat = new THREE.MeshStandardMaterial({ roughness: 0.45, metalness: 0.1 })
    const inst = new THREE.InstancedMesh(sphereGeom, sphereMat, layer.nodes.length)
    inst.name = `layer-${layerIdx}-graph-nodes`
    const dummy = new THREE.Object3D()

    for (let i = 0; i < layer.nodes.length; i++) {
      const node = layer.nodes[i]!
      const p = node.pos ?? [0, 0, 0]
      const r = graphNodeRadius(node.size)
      dummy.position.set(p[0], p[1], p[2])
      dummy.scale.set(r, r, r)
      dummy.rotation.set(0, 0, 0)
      dummy.updateMatrix()
      inst.setMatrixAt(i, dummy.matrix)
      inst.setColorAt(i, hexToThreeColor(node.color ?? theme.accent, theme.accent))
      nodePos.set(node.id, new THREE.Vector3(p[0], p[1], p[2]))
      nodeRad.set(node.id, r)
    }
    inst.instanceMatrix.needsUpdate = true
    if (inst.instanceColor) inst.instanceColor.needsUpdate = true
    inst.computeBoundingSphere()
    inst.userData = {
      pickKind: 'graph-node',
      nodes: layer.nodes,
    }
    group.add(inst)
  }

  const validEdges = layer.edges.filter((e) => nodePos.has(e.from) && nodePos.has(e.to))
  if (validEdges.length > 0) {
    const cylGeom = new THREE.CylinderGeometry(1, 1, 1, 6)
    const cylMat = new THREE.MeshStandardMaterial({ roughness: 0.65, metalness: 0.05 })
    const edgeInst = new THREE.InstancedMesh(cylGeom, cylMat, validEdges.length)
    edgeInst.name = `layer-${layerIdx}-graph-edges`

    const arrowEdges: { base: THREE.Vector3; tip: THREE.Vector3; radius: number; color: THREE.Color }[] = []
    const up = new THREE.Vector3(0, 1, 0)
    const dir = new THREE.Vector3()
    const mid = new THREE.Vector3()
    const quat = new THREE.Quaternion()
    const scale = new THREE.Vector3()
    const mat4 = new THREE.Matrix4()

    for (let i = 0; i < validEdges.length; i++) {
      const edge = validEdges[i]!
      const a = nodePos.get(edge.from)!
      const b = nodePos.get(edge.to)!
      const radius = 0.012 * clamp(edge.width ?? 1.5, 1, 8)
      const col = hexToThreeColor(edge.color ?? theme.mutedForeground, theme.mutedForeground)

      dir.subVectors(b, a)
      const fullLen = dir.length()
      if (fullLen < 1e-5) {
        mat4.makeScale(0, 0, 0)
        edgeInst.setMatrixAt(i, mat4)
        edgeInst.setColorAt(i, col)
        continue
      }

      const unitDir = dir.clone().divideScalar(fullLen)
      let segEnd = b.clone()
      if (edge.arrow) {
        const targetR = nodeRad.get(edge.to) ?? 0.08
        const coneLen = Math.min(radius * 4.5, fullLen * 0.35)
        if (fullLen > targetR + coneLen + 1e-4) {
          const tip = b.clone().addScaledVector(unitDir, -targetR)
          const base = tip.clone().addScaledVector(unitDir, -coneLen)
          segEnd = base
          arrowEdges.push({ base, tip, radius: radius * 2.4, color: col })
        }
      }

      const segDir = new THREE.Vector3().subVectors(segEnd, a)
      const segLen = Math.max(segDir.length(), 1e-5)
      mid.addVectors(a, segEnd).multiplyScalar(0.5)
      quat.setFromUnitVectors(up, segDir.normalize())
      scale.set(radius, segLen, radius)
      mat4.compose(mid, quat, scale)
      edgeInst.setMatrixAt(i, mat4)
      edgeInst.setColorAt(i, col)
    }

    edgeInst.instanceMatrix.needsUpdate = true
    if (edgeInst.instanceColor) edgeInst.instanceColor.needsUpdate = true
    edgeInst.computeBoundingSphere()
    group.add(edgeInst)

    if (arrowEdges.length > 0) {
      const coneGeom = new THREE.ConeGeometry(1, 1, 8)
      const coneMat = new THREE.MeshStandardMaterial({ roughness: 0.5, metalness: 0.1 })
      const arrowInst = new THREE.InstancedMesh(coneGeom, coneMat, arrowEdges.length)
      arrowInst.name = `layer-${layerIdx}-graph-arrows`

      for (let i = 0; i < arrowEdges.length; i++) {
        const arr = arrowEdges[i]!
        const aDir = new THREE.Vector3().subVectors(arr.tip, arr.base)
        const aLen = Math.max(aDir.length(), 1e-5)
        mid.addVectors(arr.base, arr.tip).multiplyScalar(0.5)
        quat.setFromUnitVectors(up, aDir.normalize())
        scale.set(arr.radius, aLen, arr.radius)
        mat4.compose(mid, quat, scale)
        arrowInst.setMatrixAt(i, mat4)
        arrowInst.setColorAt(i, arr.color)
      }
      arrowInst.instanceMatrix.needsUpdate = true
      if (arrowInst.instanceColor) arrowInst.instanceColor.needsUpdate = true
      arrowInst.computeBoundingSphere()
      group.add(arrowInst)
    }
  }

  return group
}

function buildBarsObject(layer: BarsLayer, layerIdx: number, theme: ModelTheme): THREE.InstancedMesh | null {
  if (layer.items.length === 0) return null
  const width = barFootprintWidth(layer.items)
  const geom = new THREE.BoxGeometry(1, 1, 1)
  const mat = new THREE.MeshStandardMaterial({ roughness: 0.5, metalness: 0.08 })
  const inst = new THREE.InstancedMesh(geom, mat, layer.items.length)
  inst.name = `layer-${layerIdx}-bars`

  const dummy = new THREE.Object3D()
  for (let i = 0; i < layer.items.length; i++) {
    const item = layer.items[i]!
    const y0 = Math.min(0, item.height)
    let y1 = Math.max(0, item.height)
    if (Math.abs(y1 - y0) < 1e-4) y1 = y0 + 0.01
    const h = y1 - y0
    dummy.position.set(item.x, y0 + h * 0.5, item.z)
    dummy.scale.set(width, h, width)
    dummy.rotation.set(0, 0, 0)
    dummy.updateMatrix()
    inst.setMatrixAt(i, dummy.matrix)
    inst.setColorAt(i, hexToThreeColor(item.color ?? theme.accent, theme.accent))
  }
  inst.instanceMatrix.needsUpdate = true
  if (inst.instanceColor) inst.instanceColor.needsUpdate = true
  inst.computeBoundingSphere()
  inst.userData = {
    pickKind: 'bar',
    items: layer.items,
  }
  return inst
}

function buildAxesGroup(
  axes: AxesSpec,
  bounds: Bounds3,
): { group: THREE.Group; ticks: AxisTick[]; titles: AxisTitle[] } {
  const group = new THREE.Group()
  group.name = 'scene-axes'

  const min = bounds.min
  const max = bounds.max
  const specs: readonly {
    axis: 'x' | 'y' | 'z'
    idx: 0 | 1 | 2
    color: string
    label?: string
  }[] = [
    { axis: 'x', idx: 0, color: AXIS_COLORS.x, label: axes.x?.label },
    { axis: 'y', idx: 1, color: AXIS_COLORS.y, label: axes.y?.label },
    { axis: 'z', idx: 2, color: AXIS_COLORS.z, label: axes.z?.label },
  ]

  const tickCount = clamp(axes.ticks ?? 5, 2, 20)
  const ticks: AxisTick[] = []
  const titles: AxisTitle[] = []

  for (const s of specs) {
    const end: [number, number, number] = [min[0], min[1], min[2]]
    end[s.idx] = max[s.idx]
    const span = Math.abs(max[s.idx] - min[s.idx])
    if (span < 1e-7) continue

    const geom = new THREE.BufferGeometry().setFromPoints([
      new THREE.Vector3(min[0], min[1], min[2]),
      new THREE.Vector3(end[0], end[1], end[2]),
    ])
    const mat = new THREE.LineBasicMaterial({ color: s.color })
    const line = new THREE.Line(geom, mat)
    line.name = `axis-${s.axis}`
    group.add(line)

    for (let step = 0; step < tickCount; step++) {
      const frac = tickCount > 1 ? step / (tickCount - 1) : 0
      const val = min[s.idx] + span * frac
      const pt: [number, number, number] = [min[0], min[1], min[2]]
      pt[s.idx] = val
      ticks.push({ axis: s.axis, value: val, text: formatTickValue(val), at: pt })
    }

    if (s.label) {
      const titleAt: [number, number, number] = [min[0], min[1], min[2]]
      titleAt[s.idx] = max[s.idx] + span * 0.1
      titles.push({ axis: s.axis, label: s.label, color: s.color, at: titleAt })
    }
  }

  return { group, ticks, titles }
}

/** Build all Three.js objects, bounds, and overlay metadata for a validated `Scene3d`. */
export function buildSceneData(spec: Scene3d, theme: ModelTheme): BuiltScene {
  const resolved = resolveSceneGraphs(spec)
  const bounds = computeSceneBounds(resolved)
  const group = new THREE.Group()
  group.name = 'scene3d-root'

  const anchoredLabels: AnchoredLabel[] = []

  for (let i = 0; i < resolved.layers.length; i++) {
    const layer = resolved.layers[i]!
    switch (layer.kind) {
      case 'points':
        if (layer.points.length > 0) group.add(buildPointsObject(layer, i))
        break
      case 'lines':
        if (layer.segments.length > 0) group.add(buildLinesObject(layer, i))
        break
      case 'mesh':
        if (layer.indices.length >= 3) group.add(buildMeshObject(layer, i))
        break
      case 'surface': {
        const mesh = buildSurfaceObject(layer, i)
        if (mesh) group.add(mesh)
        break
      }
      case 'graph': {
        group.add(buildGraphGroup(layer, i, theme))
        for (const node of layer.nodes.slice(0, 60)) {
          if (node.pos && node.label && node.label.trim().length > 0) {
            anchoredLabels.push({
              text: node.label,
              at: node.pos,
              color: node.color,
            })
          }
        }
        break
      }
      case 'bars': {
        const bars = buildBarsObject(layer, i, theme)
        if (bars) group.add(bars)
        break
      }
      case 'labels':
        for (const item of layer.items) {
          anchoredLabels.push({ text: item.text, at: item.at })
        }
        break
    }
  }

  let axesGroup: THREE.Group | null = null
  let axisTicks: AxisTick[] = []
  let axisTitles: AxisTitle[] = []
  if (resolved.axes) {
    const builtAxes = buildAxesGroup(resolved.axes, bounds)
    axesGroup = builtAxes.group
    axisTicks = builtAxes.ticks
    axisTitles = builtAxes.titles
  }

  return {
    resolved,
    group,
    axesGroup,
    bounds,
    anchoredLabels,
    axisTicks,
    axisTitles,
    legendItems: extractLegendItems(resolved),
    colorbar: extractColorbarInfo(resolved),
    summary: computeSceneSummary(resolved),
  }
}

/** Resolve picking info from a Three.js intersection hit on a scene layer object. */
export function resolveScenePick(
  object: THREE.Object3D,
  point: THREE.Vector3,
  index?: number,
  instanceId?: number,
): PickInfo | null {
  const ud = object.userData as Record<string, unknown> | undefined
  if (!ud || typeof ud.pickKind !== 'string') return null
  const fmt = (n: number) => formatTickValue(n)

  switch (ud.pickKind) {
    case 'points': {
      const pts = ud.points as [number, number, number][] | undefined
      const p: readonly [number, number, number] =
        index !== undefined && pts?.[index] ? pts[index]! : [point.x, point.y, point.z]
      const label = typeof ud.layerLabel === 'string' ? ud.layerLabel : 'Point'
      const colorSpec = ud.colorSpec as ColorSpec | undefined
      let detail = `(${fmt(p[0])}, ${fmt(p[1])}, ${fmt(p[2])})`
      let swatch: string | undefined
      if (typeof colorSpec === 'string') {
        swatch = colorSpec
      } else if (colorSpec && 'by' in colorSpec) {
        const val = scalarForPoint(p, colorSpec.by)
        detail = `${detail} · ${colorSpec.by} ${fmt(val)}`
        swatch = formatHex(sampleRampRgb(colorSpec.ramp, 0.7))
      }
      return {
        title: index !== undefined ? `${label} #${index}` : label,
        detail,
        world: p,
        color: swatch,
      }
    }
    case 'bar': {
      const items = ud.items as BarItem[] | undefined
      const bar = instanceId !== undefined ? items?.[instanceId] : undefined
      if (!bar) return null
      return {
        title: bar.label ?? `Bar #${instanceId}`,
        detail: `h ${fmt(bar.height)} at (${fmt(bar.x)}, ${fmt(bar.z)})`,
        world: [bar.x, Math.max(0, bar.height), bar.z],
        color: bar.color,
      }
    }
    case 'graph-node': {
      const nodes = ud.nodes as GraphNode[] | undefined
      const node = instanceId !== undefined ? nodes?.[instanceId] : undefined
      if (!node) return null
      const pos = node.pos ?? [point.x, point.y, point.z]
      return {
        title: node.label ?? node.id,
        detail: `id: ${node.id} · (${fmt(pos[0])}, ${fmt(pos[1])}, ${fmt(pos[2])})`,
        world: [pos[0], pos[1], pos[2]],
        color: node.color,
      }
    }
    case 'surface':
    case 'mesh':
    case 'lines': {
      const label = typeof ud.layerLabel === 'string' ? ud.layerLabel : ud.pickKind
      return {
        title: label,
        detail: `(${fmt(point.x)}, ${fmt(point.y)}, ${fmt(point.z)})`,
        world: [point.x, point.y, point.z],
      }
    }
    default:
      return null
  }
}

/**
 * React hook that builds and memoizes the Three.js scene graph for `spec` and disposes every
 * geometry, material, and texture cleanly whenever `spec` or `theme` changes or on unmount.
 */
export function useScene(spec: Scene3d, theme: ModelTheme): BuiltScene {
  const built = useMemo(() => buildSceneData(spec, theme), [spec, theme])

  useEffect(() => {
    return () => {
      disposeObject3D(built.group)
      disposeObject3D(built.axesGroup)
    }
  }, [built])

  return built
}
