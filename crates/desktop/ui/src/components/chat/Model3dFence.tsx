/**
 * `model3d` markdown fence renderer + zero-three `.scene3d` runtime validator
 * (design 236 §8.5, §14, contract §2, §7, §9).
 *
 * Intentionally has ZERO runtime imports from `three`, `@react-three/fiber`, or `@react-three/drei`:
 * `Scene3DView` is loaded dynamically via `React.lazy` only when a scene is actually opened.
 */

import { Box } from 'lucide-react'
import { Suspense, lazy, useMemo } from 'react'
import type { CustomRendererProps } from 'streamdown'
import type { Scene3d, SceneLayer } from '@/components/model3d/useScene'
import { Button } from '@/components/ui/button'
import { useSnapshot } from '@/lib/snapshot-mode'
import { FenceScope, useScopedDisclosure } from './disclosure'
import { FenceFallback } from './surface/FenceContext'

const LazyScene3DView = lazy(() => import('@/components/model3d/Scene3DView'))

// 236-SPEC-MIRROR: zero-three runtime mirror of `theuth_3d_spec::spec::validate` / `useScene.validateScene3d`
// so `registry.tsx`, `Model3dFence.tsx`, and Decks can validate `.scene3d` specs without pulling
// `three` or `d3-force-3d` into the main bundle. Parity is asserted in `model3d/scene.test.ts`.
export const MAX_SCENE3D_BYTES = 262_144
const SCENE_VERSION = 1
const MAX_LAYERS = 8
const MAX_POINTS = 20_000
const MAX_SEGMENTS = 20_000
const MAX_TRIANGLES = 50_000
const MAX_SURFACE = 256
const MAX_NODES = 2_000
const MAX_EDGES = 8_000
const MAX_BARS = 5_000
const MAX_LABELS = 200
const MAX_TITLE_CHARS = 120
const MAX_CAPTION_CHARS = 400
const MAX_AXIS_LABEL_CHARS = 40
const MAX_ITEM_LABEL_CHARS = 120
const MAX_TICKS = 20
const HEX_RE = /^#[0-9a-fA-F]{6}$/
const VALUE_FIELDS = new Set(['x', 'y', 'z', 'height', 'residual'])
const RAMPS = new Set(['viridis', 'magma', 'coolwarm', 'blues', 'greys'])

export type Scene3dValidation =
  | { ok: true; spec: Scene3d }
  | { ok: false; at: string; msg: string }

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v)
const isFiniteNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v)

function checkVec3(v: unknown, at: string): Scene3dValidation | null {
  if (!Array.isArray(v) || v.length !== 3) return { ok: false, at, msg: 'expected [x, y, z]' }
  for (let i = 0; i < 3; i++) {
    if (!isFiniteNum(v[i])) return { ok: false, at: `${at}/${i}`, msg: 'coordinate must be finite' }
  }
  return null
}

function checkHex(v: unknown, at: string): Scene3dValidation | null {
  if (typeof v !== 'string' || !HEX_RE.test(v)) {
    return { ok: false, at, msg: `invalid hex colour ${JSON.stringify(v)} (expected #rrggbb)` }
  }
  return null
}

function checkColor(v: unknown, at: string): Scene3dValidation | null {
  if (typeof v === 'string') return checkHex(v, at)
  if (isObj(v)) {
    const keys = Object.keys(v)
    for (const k of keys) {
      if (k !== 'by' && k !== 'ramp') return { ok: false, at: `${at}/${k}`, msg: `unknown color key '${k}'` }
    }
    if (typeof v.by !== 'string' || !VALUE_FIELDS.has(v.by)) {
      return { ok: false, at: `${at}/by`, msg: `unknown value field '${String(v.by)}'` }
    }
    if (typeof v.ramp !== 'string' || !RAMPS.has(v.ramp)) {
      return { ok: false, at: `${at}/ramp`, msg: `unknown ramp '${String(v.ramp)}'` }
    }
    return null
  }
  return { ok: false, at, msg: 'color must be #rrggbb or { by, ramp }' }
}

function checkOpacity(v: unknown, at: string): Scene3dValidation | null {
  if (v === undefined) return null
  if (!isFiniteNum(v) || v < 0.05 || v > 1) {
    return { ok: false, at, msg: 'opacity must be finite and in 0.05..=1.0' }
  }
  return null
}

function checkOptLabel(v: unknown, at: string, max = MAX_ITEM_LABEL_CHARS): Scene3dValidation | null {
  if (v === undefined) return null
  if (typeof v !== 'string') return { ok: false, at, msg: 'label must be a string' }
  if ([...v].length > max) return { ok: false, at, msg: `label exceeds ${max} chars` }
  return null
}

function checkAllowedKeys(obj: Record<string, unknown>, allowed: readonly string[], at: string): Scene3dValidation | null {
  for (const k of Object.keys(obj)) {
    if (!allowed.includes(k)) return { ok: false, at: `${at}/${k}`, msg: `unknown field '${k}'` }
  }
  return null
}

/** Runtime validator mirroring `theuth_3d::spec::validate` (contract §2, §7). */
export function validateScene3dSpec(raw: unknown): Scene3dValidation {
  if (!isObj(raw)) return { ok: false, at: '', msg: 'scene must be a JSON object' }
  const topKeyErr = checkAllowedKeys(raw, ['v', 'title', 'camera', 'axes', 'layers', 'legend', 'caption'], '')
  if (topKeyErr) return topKeyErr
  if (raw.v !== SCENE_VERSION) {
    return { ok: false, at: '/v', msg: `unsupported scene version ${String(raw.v)} (expected ${SCENE_VERSION})` }
  }
  const titleErr = checkOptLabel(raw.title, '/title', MAX_TITLE_CHARS)
  if (titleErr) return titleErr
  const capErr = checkOptLabel(raw.caption, '/caption', MAX_CAPTION_CHARS)
  if (capErr) return capErr

  if (!isObj(raw.camera)) return { ok: false, at: '/camera', msg: 'camera is required' }
  const cam = raw.camera
  const camKeyErr = checkAllowedKeys(cam, ['mode', 'target', 'distance', 'yaw', 'pitch', 'fov'], '/camera')
  if (camKeyErr) return camKeyErr
  if (cam.mode !== 'perspective' && cam.mode !== 'ortho') {
    return { ok: false, at: '/camera/mode', msg: 'camera mode must be "perspective" or "ortho"' }
  }
  const tgtErr = checkVec3(cam.target, '/camera/target')
  if (tgtErr) return tgtErr
  for (let i = 0; i < 3; i++) {
    if (Math.abs((cam.target as number[])[i]!) > 1e6) {
      return { ok: false, at: `/camera/target/${i}`, msg: 'camera target coordinate exceeds [-1e6, 1e6]' }
    }
  }
  if (!isFiniteNum(cam.distance) || cam.distance < 0.01 || cam.distance > 1e5) {
    return { ok: false, at: '/camera/distance', msg: 'camera distance must be finite and in 0.01..=1e5' }
  }
  if (!isFiniteNum(cam.yaw) || cam.yaw < -360 || cam.yaw > 360) {
    return { ok: false, at: '/camera/yaw', msg: 'camera yaw must be finite and in -360..=360 degrees' }
  }
  if (!isFiniteNum(cam.pitch) || cam.pitch < -89 || cam.pitch > 89) {
    return { ok: false, at: '/camera/pitch', msg: 'camera pitch must be finite and in -89..=89 degrees' }
  }
  if (cam.fov !== undefined) {
    if (cam.mode !== 'perspective') {
      return { ok: false, at: '/camera/fov', msg: 'fov is only valid for perspective cameras' }
    }
    if (!isFiniteNum(cam.fov) || cam.fov < 10 || cam.fov > 100) {
      return { ok: false, at: '/camera/fov', msg: 'camera fov must be finite and in 10..=100 degrees' }
    }
  }

  if (raw.axes !== undefined) {
    if (!isObj(raw.axes)) return { ok: false, at: '/axes', msg: 'axes must be an object' }
    const axKeyErr = checkAllowedKeys(raw.axes, ['x', 'y', 'z', 'grid', 'ticks'], '/axes')
    if (axKeyErr) return axKeyErr
    for (const axis of ['x', 'y', 'z'] as const) {
      const a = raw.axes[axis]
      if (a !== undefined) {
        if (!isObj(a)) return { ok: false, at: `/axes/${axis}`, msg: 'axis must be an object' }
        const err = checkAllowedKeys(a, ['label'], `/axes/${axis}`)
        if (err) return err
        if (typeof a.label !== 'string') return { ok: false, at: `/axes/${axis}/label`, msg: 'axis label must be a string' }
        if ([...a.label].length > MAX_AXIS_LABEL_CHARS) {
          return { ok: false, at: `/axes/${axis}/label`, msg: `axis label exceeds ${MAX_AXIS_LABEL_CHARS} chars` }
        }
      }
    }
    if (raw.axes.grid !== undefined && typeof raw.axes.grid !== 'boolean') {
      return { ok: false, at: '/axes/grid', msg: 'axes.grid must be a boolean' }
    }
    if (raw.axes.ticks !== undefined) {
      if (!isFiniteNum(raw.axes.ticks) || !Number.isInteger(raw.axes.ticks) || raw.axes.ticks < 1 || raw.axes.ticks > MAX_TICKS) {
        return { ok: false, at: '/axes/ticks', msg: `ticks must be an integer in 1..=${MAX_TICKS}` }
      }
    }
  }

  if (raw.legend !== undefined) {
    if (!isObj(raw.legend)) return { ok: false, at: '/legend', msg: 'legend must be an object' }
    const lgErr = checkAllowedKeys(raw.legend, ['items'], '/legend')
    if (lgErr) return lgErr
    if (!Array.isArray(raw.legend.items)) return { ok: false, at: '/legend/items', msg: 'legend.items must be an array' }
    for (let i = 0; i < raw.legend.items.length; i++) {
      const it = raw.legend.items[i]
      if (!isObj(it)) return { ok: false, at: `/legend/items/${i}`, msg: 'legend item must be an object' }
      const err = checkAllowedKeys(it, ['label', 'color'], `/legend/items/${i}`)
      if (err) return err
      if (typeof it.label !== 'string') return { ok: false, at: `/legend/items/${i}/label`, msg: 'label must be a string' }
      if ([...it.label].length > MAX_ITEM_LABEL_CHARS) {
        return { ok: false, at: `/legend/items/${i}/label`, msg: `legend label exceeds ${MAX_ITEM_LABEL_CHARS} chars` }
      }
      const hexErr = checkHex(it.color, `/legend/items/${i}/color`)
      if (hexErr) return hexErr
    }
  }

  if (!Array.isArray(raw.layers) || raw.layers.length === 0) {
    return { ok: false, at: '/layers', msg: 'scene must have at least 1 layer' }
  }
  if (raw.layers.length > MAX_LAYERS) {
    return { ok: false, at: '/layers', msg: `${raw.layers.length} layers exceeds MAX_LAYERS (${MAX_LAYERS})` }
  }

  for (let idx = 0; idx < raw.layers.length; idx++) {
    const l = raw.layers[idx]
    const base = `/layers/${idx}`
    if (!isObj(l) || typeof l.kind !== 'string') {
      return { ok: false, at: base, msg: 'layer must be an object with a string kind' }
    }
    switch (l.kind) {
      case 'points': {
        const ke = checkAllowedKeys(l, ['kind', 'points', 'color', 'size', 'label', 'opacity'], base)
        if (ke) return ke
        if (!Array.isArray(l.points)) return { ok: false, at: `${base}/points`, msg: 'points must be an array' }
        if (l.points.length > MAX_POINTS) {
          return { ok: false, at: `${base}/points`, msg: `${l.points.length} points exceeds MAX_POINTS (${MAX_POINTS})` }
        }
        for (let i = 0; i < l.points.length; i++) {
          const e = checkVec3(l.points[i], `${base}/points/${i}`)
          if (e) return e
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return ce
        if (l.size !== undefined && (!isFiniteNum(l.size) || l.size < 1 || l.size > 24)) {
          return { ok: false, at: `${base}/size`, msg: 'point size must be finite and in 1..=24 px' }
        }
        const le = checkOptLabel(l.label, `${base}/label`)
        if (le) return le
        const oe = checkOpacity(l.opacity, `${base}/opacity`)
        if (oe) return oe
        break
      }
      case 'lines': {
        const ke = checkAllowedKeys(l, ['kind', 'segments', 'color', 'width', 'label', 'opacity'], base)
        if (ke) return ke
        if (!Array.isArray(l.segments)) return { ok: false, at: `${base}/segments`, msg: 'segments must be an array' }
        if (l.segments.length > MAX_SEGMENTS) {
          return { ok: false, at: `${base}/segments`, msg: `${l.segments.length} segments exceeds MAX_SEGMENTS (${MAX_SEGMENTS})` }
        }
        for (let i = 0; i < l.segments.length; i++) {
          const seg = l.segments[i]
          if (!Array.isArray(seg) || seg.length !== 2) return { ok: false, at: `${base}/segments/${i}`, msg: 'segment must be [p0, p1]' }
          const e0 = checkVec3(seg[0], `${base}/segments/${i}/0`)
          if (e0) return e0
          const e1 = checkVec3(seg[1], `${base}/segments/${i}/1`)
          if (e1) return e1
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return ce
        if (l.width !== undefined && (!isFiniteNum(l.width) || l.width < 1 || l.width > 8)) {
          return { ok: false, at: `${base}/width`, msg: 'line width must be finite and in 1..=8 px' }
        }
        const le = checkOptLabel(l.label, `${base}/label`)
        if (le) return le
        const oe = checkOpacity(l.opacity, `${base}/opacity`)
        if (oe) return oe
        break
      }
      case 'mesh': {
        const ke = checkAllowedKeys(l, ['kind', 'vertices', 'indices', 'color', 'opacity', 'wireframe'], base)
        if (ke) return ke
        if (!Array.isArray(l.vertices)) return { ok: false, at: `${base}/vertices`, msg: 'vertices must be an array' }
        if (!Array.isArray(l.indices)) return { ok: false, at: `${base}/indices`, msg: 'indices must be an array' }
        if (l.indices.length % 3 !== 0) {
          return { ok: false, at: `${base}/indices`, msg: `mesh indices length (${l.indices.length}) must be a multiple of 3` }
        }
        const tris = l.indices.length / 3
        if (tris > MAX_TRIANGLES) {
          return { ok: false, at: `${base}/indices`, msg: `${tris} triangles exceeds MAX_TRIANGLES (${MAX_TRIANGLES})` }
        }
        for (let i = 0; i < l.vertices.length; i++) {
          const e = checkVec3(l.vertices[i], `${base}/vertices/${i}`)
          if (e) return e
        }
        const nv = l.vertices.length
        for (let i = 0; i < l.indices.length; i++) {
          const vi = l.indices[i]
          if (!isFiniteNum(vi) || !Number.isInteger(vi) || vi < 0 || vi >= nv) {
            return { ok: false, at: `${base}/indices/${i}`, msg: `vertex index ${String(vi)} out of range (vertices len ${nv})` }
          }
        }
        const ce = checkColor(l.color, `${base}/color`)
        if (ce) return ce
        const oe = checkOpacity(l.opacity, `${base}/opacity`)
        if (oe) return oe
        if (l.wireframe !== undefined && typeof l.wireframe !== 'boolean') {
          return { ok: false, at: `${base}/wireframe`, msg: 'wireframe must be a boolean' }
        }
        break
      }
      case 'surface': {
        const ke = checkAllowedKeys(l, ['kind', 'grid', 'heights', 'color', 'opacity', 'ramp'], base)
        if (ke) return ke
        if (!isObj(l.grid)) return { ok: false, at: `${base}/grid`, msg: 'grid is required' }
        const gke = checkAllowedKeys(l.grid, ['nx', 'ny'], `${base}/grid`)
        if (gke) return gke
        const { nx, ny } = l.grid
        if (!isFiniteNum(nx) || !Number.isInteger(nx) || nx < 1 || nx > MAX_SURFACE) {
          return { ok: false, at: `${base}/grid/nx`, msg: `grid.nx (${String(nx)}) must be in 1..=${MAX_SURFACE}` }
        }
        if (!isFiniteNum(ny) || !Number.isInteger(ny) || ny < 1 || ny > MAX_SURFACE) {
          return { ok: false, at: `${base}/grid/ny`, msg: `grid.ny (${String(ny)}) must be in 1..=${MAX_SURFACE}` }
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
        if (ce) return ce
        const oe = checkOpacity(l.opacity, `${base}/opacity`)
        if (oe) return oe
        if (l.ramp !== undefined && (typeof l.ramp !== 'string' || !RAMPS.has(l.ramp))) {
          return { ok: false, at: `${base}/ramp`, msg: `unknown ramp '${String(l.ramp)}'` }
        }
        break
      }
      case 'graph': {
        const ke = checkAllowedKeys(l, ['kind', 'nodes', 'edges'], base)
        if (ke) return ke
        if (!Array.isArray(l.nodes)) return { ok: false, at: `${base}/nodes`, msg: 'nodes must be an array' }
        if (!Array.isArray(l.edges)) return { ok: false, at: `${base}/edges`, msg: 'edges must be an array' }
        if (l.nodes.length > MAX_NODES) {
          return { ok: false, at: `${base}/nodes`, msg: `${l.nodes.length} nodes exceeds MAX_NODES (${MAX_NODES})` }
        }
        if (l.edges.length > MAX_EDGES) {
          return { ok: false, at: `${base}/edges`, msg: `${l.edges.length} edges exceeds MAX_EDGES (${MAX_EDGES})` }
        }
        const ids = new Set<string>()
        for (let i = 0; i < l.nodes.length; i++) {
          const n = l.nodes[i]
          if (!isObj(n)) return { ok: false, at: `${base}/nodes/${i}`, msg: 'graph node must be an object' }
          const nke = checkAllowedKeys(n, ['id', 'label', 'pos', 'size', 'color'], `${base}/nodes/${i}`)
          if (nke) return nke
          if (typeof n.id !== 'string' || n.id.length === 0) {
            return { ok: false, at: `${base}/nodes/${i}/id`, msg: 'graph node id must be non-empty' }
          }
          if (ids.has(n.id)) return { ok: false, at: `${base}/nodes/${i}/id`, msg: `duplicate graph node id '${n.id}'` }
          ids.add(n.id)
          if (n.pos !== undefined) {
            const pe = checkVec3(n.pos, `${base}/nodes/${i}/pos`)
            if (pe) return pe
          }
          if (n.size !== undefined && (!isFiniteNum(n.size) || n.size <= 0 || n.size > 100)) {
            return { ok: false, at: `${base}/nodes/${i}/size`, msg: 'graph node size must be finite and in (0, 100]' }
          }
          if (n.color !== undefined) {
            const he = checkHex(n.color, `${base}/nodes/${i}/color`)
            if (he) return he
          }
          const le = checkOptLabel(n.label, `${base}/nodes/${i}/label`)
          if (le) return le
        }
        for (let i = 0; i < l.edges.length; i++) {
          const e = l.edges[i]
          if (!isObj(e)) return { ok: false, at: `${base}/edges/${i}`, msg: 'graph edge must be an object' }
          const eke = checkAllowedKeys(e, ['from', 'to', 'color', 'width', 'arrow'], `${base}/edges/${i}`)
          if (eke) return eke
          if (typeof e.from !== 'string' || !ids.has(e.from)) {
            return { ok: false, at: `${base}/edges/${i}/from`, msg: `edge references unknown node '${String(e.from)}'` }
          }
          if (typeof e.to !== 'string' || !ids.has(e.to)) {
            return { ok: false, at: `${base}/edges/${i}/to`, msg: `edge references unknown node '${String(e.to)}'` }
          }
          if (e.color !== undefined) {
            const he = checkHex(e.color, `${base}/edges/${i}/color`)
            if (he) return he
          }
          if (e.width !== undefined && (!isFiniteNum(e.width) || e.width < 1 || e.width > 8)) {
            return { ok: false, at: `${base}/edges/${i}/width`, msg: 'edge width must be finite and in 1..=8 px' }
          }
          if (e.arrow !== undefined && typeof e.arrow !== 'boolean') {
            return { ok: false, at: `${base}/edges/${i}/arrow`, msg: 'edge arrow must be a boolean' }
          }
        }
        break
      }
      case 'bars': {
        const ke = checkAllowedKeys(l, ['kind', 'items'], base)
        if (ke) return ke
        if (!Array.isArray(l.items)) return { ok: false, at: `${base}/items`, msg: 'bars items must be an array' }
        if (l.items.length > MAX_BARS) {
          return { ok: false, at: `${base}/items`, msg: `${l.items.length} bars exceeds MAX_BARS (${MAX_BARS})` }
        }
        for (let i = 0; i < l.items.length; i++) {
          const b = l.items[i]
          if (!isObj(b)) return { ok: false, at: `${base}/items/${i}`, msg: 'bar item must be an object' }
          const bke = checkAllowedKeys(b, ['x', 'z', 'height', 'color', 'label'], `${base}/items/${i}`)
          if (bke) return bke
          if (!isFiniteNum(b.x)) return { ok: false, at: `${base}/items/${i}/x`, msg: 'bar x must be finite' }
          if (!isFiniteNum(b.z)) return { ok: false, at: `${base}/items/${i}/z`, msg: 'bar z must be finite' }
          if (!isFiniteNum(b.height)) return { ok: false, at: `${base}/items/${i}/height`, msg: 'bar height must be finite' }
          if (b.color !== undefined) {
            const he = checkHex(b.color, `${base}/items/${i}/color`)
            if (he) return he
          }
          const le = checkOptLabel(b.label, `${base}/items/${i}/label`)
          if (le) return le
        }
        break
      }
      case 'labels': {
        const ke = checkAllowedKeys(l, ['kind', 'items'], base)
        if (ke) return ke
        if (!Array.isArray(l.items)) return { ok: false, at: `${base}/items`, msg: 'labels items must be an array' }
        if (l.items.length > MAX_LABELS) {
          return { ok: false, at: `${base}/items`, msg: `${l.items.length} labels exceeds MAX_LABELS (${MAX_LABELS})` }
        }
        for (let i = 0; i < l.items.length; i++) {
          const it = l.items[i]
          if (!isObj(it)) return { ok: false, at: `${base}/items/${i}`, msg: 'label item must be an object' }
          const ike = checkAllowedKeys(it, ['text', 'at'], `${base}/items/${i}`)
          if (ike) return ike
          if (typeof it.text !== 'string' || it.text.length === 0) {
            return { ok: false, at: `${base}/items/${i}/text`, msg: 'label text must be non-empty' }
          }
          if ([...it.text].length > MAX_ITEM_LABEL_CHARS) {
            return { ok: false, at: `${base}/items/${i}/text`, msg: `label text exceeds ${MAX_ITEM_LABEL_CHARS} chars` }
          }
          const ae = checkVec3(it.at, `${base}/items/${i}/at`)
          if (ae) return ae
        }
        break
      }
      default:
        return { ok: false, at: `${base}/kind`, msg: `unknown layer kind '${l.kind}'` }
    }
  }

  return { ok: true, spec: raw as unknown as Scene3d }
}

export function parseScene3dJson(code: string): Scene3dValidation {
  const bytes = new TextEncoder().encode(code).length
  if (bytes > MAX_SCENE3D_BYTES) {
    return { ok: false, at: '', msg: `spec is ${bytes} bytes, exceeding cap of ${MAX_SCENE3D_BYTES} bytes` }
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(code)
  } catch (err) {
    return { ok: false, at: '', msg: `invalid .scene3d JSON: ${err instanceof Error ? err.message : String(err)}` }
  }
  return validateScene3dSpec(parsed)
}

function layerItemCount(layer: SceneLayer): number {
  switch (layer.kind) {
    case 'points':
      return layer.points.length
    case 'lines':
      return layer.segments.length
    case 'mesh':
      return Math.floor(layer.indices.length / 3)
    case 'surface':
      return layer.grid.nx * layer.grid.ny
    case 'graph':
      return layer.nodes.length
    case 'bars':
      return layer.items.length
    case 'labels':
      return layer.items.length
  }
}

export function sceneSummaryLine(spec: Scene3d): string {
  const pts = spec.layers.reduce((sum, l) => sum + layerItemCount(l), 0)
  return `▦ scene · ${spec.layers.length} layers · ${pts} points`
}

export type Model3dFenceProps = CustomRendererProps & {
  /** In boards/notes, show a static summary until clicked ("Open"), then orbit (design §6.2, §8.5). */
  clickToOpen?: boolean
  bare?: boolean
  height?: number
}

export function Model3dFence(props: Model3dFenceProps) {
  return (
    <FenceScope code={props.code}>
      <Model3dFenceBody {...props} />
    </FenceScope>
  )
}

function Model3dFenceBody({ code, isIncomplete, clickToOpen = false, bare = false, height = 420 }: Model3dFenceProps) {
  const snap = useSnapshot()
  const [opened, setOpened] = useScopedDisclosure('open', !clickToOpen)
  const result = useMemo(() => (isIncomplete ? null : parseScene3dJson(code)), [code, isIncomplete])

  if (isIncomplete || !result) {
    return (
      <div
        data-model3d-fence="streaming"
        className="my-2 flex h-24 items-center gap-2 rounded-xl border border-border-subtle bg-layer-1 px-4 text-xs text-fg-tertiary"
      >
        <Box className="size-4 animate-pulse" aria-hidden />
        <span>Building 3D scene…</span>
      </div>
    )
  }

  if (!result.ok) {
    const detail = result.at ? `${result.at}: ${result.msg}` : result.msg
    return <FenceFallback error={detail} source={code} title="3D scene unavailable" />
  }

  const summary = sceneSummaryLine(result.spec)

  if (snap || !opened) {
    return (
      <div
        data-model3d-fence={snap ? 'snapshot' : 'collapsed'}
        className="my-2 flex items-center justify-between gap-3 rounded-xl border border-border-subtle bg-layer-1 px-4 py-3 text-sm"
      >
        <div className="flex min-w-0 items-center gap-2.5">
          <Box className="size-4 shrink-0 text-fg-secondary" aria-hidden />
          <div className="min-w-0">
            <div className="truncate font-medium text-fg-primary">
              {result.spec.title || summary}
            </div>
            <div className="truncate text-xs text-fg-tertiary">
              {result.spec.title ? summary : result.spec.caption || 'Interactive 3D scene'}
            </div>
          </div>
        </div>
        {!snap && (
          <Button type="button" size="sm" variant="outline" onClick={() => setOpened(true)}>
            Open
          </Button>
        )}
      </div>
    )
  }

  return (
    <div data-model3d-fence="live" className="my-2">
      <span className="sr-only">
        {result.spec.title ? `${result.spec.title} — ` : ''}
        {summary}
        {result.spec.caption ? `. ${result.spec.caption}` : ''}
      </span>
      <Suspense
        fallback={
          <div
            style={{ height }}
            className="flex items-center justify-center rounded-xl border border-border-subtle bg-layer-1 text-xs text-fg-tertiary"
          >
            Loading 3D scene…
          </div>
        }
      >
        <LazyScene3DView spec={result.spec} height={height} bare={bare} />
      </Suspense>
    </div>
  )
}
