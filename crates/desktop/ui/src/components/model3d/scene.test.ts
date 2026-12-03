import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import * as THREE from 'three'
import { describe, expect, test } from 'vitest'
import { validateScene3dSpec } from '../chat/Model3dFence'
import { disposeObject3D } from './dispose'
import {
  RAMP_NAMES,
  rampCssGradient,
  rampLut,
  resolveModelTheme,
  sampleRampRgb,
} from './theme'
import {
  type GraphLayer,
  type Scene3d,
  buildSceneData,
  layoutGraph3d,
  projectWorldToPixel,
  resolveScenePick,
  validateScene3d,
} from './useScene'

const FIXTURE_DIR = resolve(__dirname, '../../../../../theuth-3d/tests/fixtures')

const VALID_FIXTURES = [
  'points-by-residual',
  'lines',
  'mesh',
  'surface',
  'graph-with-pos',
  'bars',
  'labels',
  'maximal',
] as const

interface CameraExpectation {
  marker_world: [number, number, number]
  marker_px: [number, number]
  size: number
  appearance: 'dark' | 'light'
}

function loadJson<T>(file: string): T {
  return JSON.parse(readFileSync(resolve(FIXTURE_DIR, file), 'utf8')) as T
}

describe('Scene3D conformance fixtures and camera framing parity', () => {
  for (const name of VALID_FIXTURES) {
    test(`fixture "${name}" validates, builds Three.js objects, and frames edge marker within 2 px`, () => {
      const raw = loadJson<unknown>(`${name}.scene3d.json`)
      const camExp = loadJson<CameraExpectation>(`${name}.camera.json`)

      const validated = validateScene3d(raw)
      expect(validated.ok).toBe(true)
      if (!validated.ok) return

      const spec: Scene3d = validated.scene
      const px = projectWorldToPixel(camExp.marker_world, spec.camera, camExp.size, camExp.size)
      expect(px).not.toBeNull()
      if (px) {
        const dx = Math.abs(px[0] - camExp.marker_px[0])
        const dy = Math.abs(px[1] - camExp.marker_px[1])
        const dist = Math.hypot(dx, dy)
        expect(dist).toBeLessThanOrEqual(2.0)
      }

      const theme = resolveModelTheme(null, camExp.appearance)
      const built = buildSceneData(spec, theme)
      expect(built.bounds.max[0]).toBeGreaterThanOrEqual(built.bounds.min[0])
      expect(built.bounds.max[1]).toBeGreaterThanOrEqual(built.bounds.min[1])
      expect(built.bounds.max[2]).toBeGreaterThanOrEqual(built.bounds.min[2])
      expect(built.summary.length).toBeGreaterThan(0)
      if (spec.layers.some((l) => l.kind !== 'labels')) {
        expect(built.group.children.length).toBeGreaterThan(0)
      }

      disposeObject3D(built.group)
      disposeObject3D(built.axesGroup)
    })
  }

  test('fixture "invalid" is rejected with the exact JSON pointer /layers/0/indices/2', () => {
    const raw = loadJson<unknown>('invalid.scene3d.json')
    const res = validateScene3d(raw)
    expect(res.ok).toBe(false)
    if (!res.ok) {
      expect(res.at).toBe('/layers/0/indices/2')
    }
  })

  test('Model3dFence zero-three validator agrees with useScene.validateScene3d on all 9 fixtures', () => {
    const allFixtures = [...VALID_FIXTURES, 'invalid'] as const
    for (const name of allFixtures) {
      const raw = loadJson<unknown>(`${name}.scene3d.json`)
      const a = validateScene3d(raw)
      const b = validateScene3dSpec(raw)
      expect(b.ok, `parity mismatch on ${name}`).toBe(a.ok)
      if (!a.ok && !b.ok) {
        expect(b.at, `pointer mismatch on ${name}`).toBe(a.at)
      }
    }
  })
})

describe('256-entry colour ramps match Rust ramps.rs byte-for-byte', () => {
  test('all five named ramps have 256 entries and match Rust control stops', () => {
    for (const ramp of RAMP_NAMES) {
      expect(rampLut(ramp)).toHaveLength(256)
      expect(rampCssGradient(ramp)).toContain('linear-gradient(to right')
    }
    expect(sampleRampRgb('viridis', 0)).toEqual([68, 1, 84])
    expect(sampleRampRgb('viridis', 1)).toEqual([253, 231, 37])
    expect(sampleRampRgb('coolwarm', 0.5)).toEqual([221, 220, 219])
    expect(sampleRampRgb('coolwarm', 1)).toEqual([180, 4, 38])
    expect(sampleRampRgb('magma', 0)).toEqual([0, 0, 4])
    expect(sampleRampRgb('blues', 0)).toEqual([247, 251, 255])
    expect(sampleRampRgb('greys', 1)).toEqual([0, 0, 0])
  })
})

describe('Seeded d3-force-3d layout and picking', () => {
  test('layoutGraph3d is deterministic and keeps pinned nodes fixed', () => {
    const graph: GraphLayer = {
      kind: 'graph',
      nodes: [
        { id: 'a', label: 'Anchor', pos: [2, -1, 0.5] },
        { id: 'b', label: 'B' },
        { id: 'c', label: 'C' },
        { id: 'd', label: 'D' },
      ],
      edges: [
        { from: 'a', to: 'b' },
        { from: 'b', to: 'c' },
        { from: 'c', to: 'd' },
        { from: 'd', to: 'a' },
      ],
    }

    const run1 = layoutGraph3d(graph)
    const run2 = layoutGraph3d(graph)
    expect(run1).toEqual(run2)
    expect(run1.nodes[0]?.pos).toEqual([2, -1, 0.5])
    for (const node of run1.nodes) {
      expect(node.pos).toBeDefined()
      expect(node.pos?.every((c) => Number.isFinite(c))).toBe(true)
    }
  })

  test('resolveScenePick formats hover info for points, bars, and graph nodes', () => {
    const theme = resolveModelTheme(null, 'dark')
    const maximal = loadJson<Scene3d>('maximal.scene3d.json')
    const built = buildSceneData(maximal, theme)

    const pointsObj = built.group.getObjectByName('layer-1-points')
    expect(pointsObj).toBeDefined()
    const ptPick = resolveScenePick(pointsObj!, new THREE.Vector3(0, 0.9, 0), 1)
    expect(ptPick?.title).toBe('probes #1')
    expect(ptPick?.detail).toContain('y 0.9')

    const barsObj = built.group.getObjectByName('layer-5-bars')
    expect(barsObj).toBeDefined()
    const barPick = resolveScenePick(barsObj!, new THREE.Vector3(1.1, 0.95, 0), undefined, 1)
    expect(barPick?.title).toBe('B2')
    expect(barPick?.detail).toContain('h 0.95')

    const graphNodesObj = built.group.getObjectByName('layer-4-graph-nodes')
    expect(graphNodesObj).toBeDefined()
    const nodePick = resolveScenePick(graphNodesObj!, new THREE.Vector3(0.9, 0.3, 0.8), undefined, 1)
    expect(nodePick?.title).toBe('n2')
    expect(nodePick?.detail).toContain('id: n2')

    expect(built.colorbar?.ramp).toBe('blues')
    expect(built.legendItems).toHaveLength(2)

    disposeObject3D(built.group)
    disposeObject3D(built.axesGroup)
  })
})
