import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import { SnapshotContext, type SnapshotMode } from '@/lib/snapshot-mode'
import { Model3dFence, parseScene3dJson, sceneSummaryLine, validateScene3dSpec } from '../Model3dFence'
import { COMPONENT_NAMES, COMPONENTS, model3DProps, scene3DProps } from './catalog'
import { JsonRenderFence } from './JsonRenderFence'
import { parseSpec } from './parse'
import { getRegistry } from './registry'

const VALID_SCENE = {
  v: 1,
  title: 'Residuals by station',
  camera: { mode: 'perspective', target: [0, 0, 0], distance: 4.2, yaw: 35, pitch: 18, fov: 42 },
  layers: [
    { kind: 'points', points: [[0.1, 0.2, 0.3], [1, 2, 3]], color: '#7fb2ff', size: 3, label: 'stations' },
  ],
  caption: 'Colour is residual.',
}

describe('236 P4 surface catalog & registry (Model3D, Scene3D, model3d fence)', () => {
  test('catalog places Model3D and Scene3D right after Heatmap', () => {
    const heatmapIdx = COMPONENT_NAMES.indexOf('Heatmap')
    expect(heatmapIdx).toBeGreaterThan(-1)
    expect(COMPONENT_NAMES[heatmapIdx + 1]).toBe('Model3D')
    expect(COMPONENT_NAMES[heatmapIdx + 2]).toBe('Scene3D')
    expect(COMPONENTS.Model3D).toBe(model3DProps)
    expect(COMPONENTS.Scene3D).toBe(scene3DProps)
  })

  test('zod schemas accept valid props and reject invalid fields/bounds', () => {
    expect(
      model3DProps.safeParse({
        artifact: 'artifacts/flange.glb',
        view: 'iso',
        height: 420,
        caption: 'Flange',
        wireframe: false,
        measure: true,
      }).success,
    ).toBe(true)
    expect(model3DProps.safeParse({ artifact: 'flange.glb', height: 100 }).success).toBe(false)
    expect(model3DProps.safeParse({ artifact: 'flange.glb', extra: 1 }).success).toBe(false)

    expect(scene3DProps.safeParse({ spec: VALID_SCENE, height: 380, caption: 'Stations' }).success).toBe(true)
    expect(scene3DProps.safeParse({ spec: VALID_SCENE, height: 1500 }).success).toBe(false)
    expect(scene3DProps.safeParse({ spec: VALID_SCENE, unknown: true }).success).toBe(false)
  })

  test('parseSpec enforces Model3D and Scene3D constraints', () => {
    const okModel = parseSpec(
      JSON.stringify({
        root: 'm',
        elements: { m: { type: 'Model3D', props: { artifact: 'artifacts/flange.glb', view: 'hero', height: 400 } } },
      }),
    )
    expect('spec' in okModel).toBe(true)

    const emptyArtifact = parseSpec(
      JSON.stringify({
        root: 'm',
        elements: { m: { type: 'Model3D', props: { artifact: '   ' } } },
      }),
    )
    expect('error' in emptyArtifact && emptyArtifact.error).toContain('/elements/m/props/artifact')

    const badView = parseSpec(
      JSON.stringify({
        root: 'm',
        elements: { m: { type: 'Model3D', props: { artifact: 'a.glb', view: 'spin' } } },
      }),
    )
    expect('error' in badView && badView.error).toContain('/elements/m/props/view')

    const okScene = parseSpec(
      JSON.stringify({
        root: 's',
        elements: { s: { type: 'Scene3D', props: { spec: VALID_SCENE, height: 360 } } },
      }),
    )
    expect('spec' in okScene).toBe(true)

    const nonObjectSpec = parseSpec(
      JSON.stringify({
        root: 's',
        elements: { s: { type: 'Scene3D', props: { spec: 'not-an-object' } } },
      }),
    )
    expect('error' in nonObjectSpec && nonObjectSpec.error).toContain('/elements/s/props/spec')

    const longCaptionModel = parseSpec(
      JSON.stringify({
        root: 'm',
        elements: { m: { type: 'Model3D', props: { artifact: 'a.glb', caption: 'x'.repeat(401) } } },
      }),
    )
    expect('spec' in longCaptionModel).toBe(true)

    const longCaptionScene = parseSpec(
      JSON.stringify({
        root: 's',
        elements: { s: { type: 'Scene3D', props: { spec: VALID_SCENE, caption: 'x'.repeat(401) } } },
      }),
    )
    expect('spec' in longCaptionScene).toBe(true)
  })

  test('registry routes Model3D and Scene3D cleanly (snapshot + error + live)', () => {
    expect(getRegistry().Model3D).toBeTypeOf('function')
    expect(getRegistry().Scene3D).toBeTypeOf('function')

    const snapValue = { appearance: 'light', width: 720, root: null as unknown as HTMLElement, fail: () => {} } satisfies SnapshotMode
    const renderThroughFence = (type: string, props: unknown, snap = false) => {
      const code = JSON.stringify({ root: 'x', elements: { x: { type, props } } })
      const node = createElement(JsonRenderFence, { code, isIncomplete: false, language: 'json-render' })
      return renderToStaticMarkup(
        snap ? createElement(SnapshotContext.Provider, { value: snapValue }, node) : node,
      )
    }

    const modelSnap = renderThroughFence(
      'Model3D',
      { artifact: 'artifacts/flange.glb', view: 'hero', caption: '40x30x4 mm' },
      true,
    )
    expect(modelSnap).toContain('data-surface-model3d="snapshot"')
    expect(modelSnap).toContain('▣ flange.glb · hero')
    expect(modelSnap).toContain('40x30x4 mm')

    const sceneSnap = renderThroughFence('Scene3D', { spec: VALID_SCENE }, true)
    expect(sceneSnap).toContain('data-surface-scene3d="snapshot"')
    expect(sceneSnap).toContain('▦ scene · 1 layers · 2 points')

    const sceneErr = renderThroughFence('Scene3D', {
      spec: {
        v: 1,
        camera: { mode: 'ortho', target: [0, 0, 0], distance: 4, yaw: 0, pitch: 0, fov: 45 },
        layers: [{ kind: 'points', points: [[0, 0, 0]], color: '#7fb2ff' }],
      },
    })
    expect(sceneErr).toContain('data-surface-scene3d="error"')
    expect(sceneErr).toContain('/camera/fov')
  })

  test('Model3dFence validates specs and supports clickToOpen & snapshot modes', () => {
    const ok = parseScene3dJson(JSON.stringify(VALID_SCENE))
    expect(ok.ok).toBe(true)
    if (ok.ok) expect(sceneSummaryLine(ok.spec)).toBe('▦ scene · 1 layers · 2 points')

    const bad = validateScene3dSpec({ ...VALID_SCENE, v: 99 })
    expect(bad.ok).toBe(false)
    if (!bad.ok) expect(bad.at).toBe('/v')

    const collapsed = renderToStaticMarkup(
      createElement(Model3dFence, {
        code: JSON.stringify(VALID_SCENE),
        isIncomplete: false,
        language: 'model3d',
        clickToOpen: true,
      } as never),
    )
    expect(collapsed).toContain('data-model3d-fence="collapsed"')
    expect(collapsed).toContain('Open')
    expect(collapsed).toContain('Residuals by station')

    const invalid = renderToStaticMarkup(
      createElement(Model3dFence, {
        code: '{bad json',
        isIncomplete: false,
        language: 'model3d',
      } as never),
    )
    expect(invalid).toContain('3D scene unavailable')
  })
})
