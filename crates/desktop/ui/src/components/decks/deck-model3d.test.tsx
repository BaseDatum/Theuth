import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import { computeSectionBindReport } from './deck-bind'
import { formatSectionKind } from './deck-format'
import { collectStaticSectionErrors } from './deck-render-client'
import { DeckModel3dSection, interpolateDeckModel3dTemplate } from './DeckSurfaceSection'
import type { DeckSection } from './types'

const TEMPLATE = JSON.stringify({
  v: 1,
  title: 'Run {{data.run}}',
  camera: { mode: 'perspective', target: [0, 0, 0], distance: '{{data.distance}}', yaw: 35, pitch: 18, fov: 42 },
  layers: [{ kind: 'points', points: '{{data.points}}', color: '#7fb2ff', size: 3 }],
})

function makeSection(overrides: Partial<DeckSection> = {}): DeckSection {
  return {
    id: 'sec-3d',
    alias: 's1',
    kind: 'model_3d',
    title: '3D Scatter',
    content: TEMPLATE,
    col_span: 6,
    data_key: null,
    archived: false,
    rev: 1,
    rank: 1000,
    created_at: 0,
    created_by: 'owner',
    updated_at: 0,
    updated_by: 'owner',
    ...overrides,
  }
}

describe('236 P4 Deck model_3d section', () => {
  test('formatSectionKind labels model_3d cleanly', () => {
    expect(formatSectionKind('model_3d')).toBe('3D Scene')
  })

  test('interpolates {{data.x}} holes (quoted and unquoted) and validates clean frames', () => {
    const frame = {
      data: {
        run: '42',
        distance: 4.5,
        points: [[0, 0, 0], [1, 2, 3]],
      },
    }
    const interpolated = interpolateDeckModel3dTemplate(TEMPLATE, frame, null)
    const parsed = JSON.parse(interpolated)
    expect(parsed.title).toBe('Run 42')
    expect(parsed.camera.distance).toBe(4.5)
    expect(parsed.layers[0].points).toEqual([[0, 0, 0], [1, 2, 3]])

    const errs = collectStaticSectionErrors(
      { section_id: 'sec-3d', alias: 's1', kind: 'model_3d', title: '3D', content: TEMPLATE, bind_status: 'bound' },
      frame,
      null,
      'deck-1',
    )
    expect(errs).toEqual([])

    const unquoted = '{"v":1,"camera":{"mode":"perspective","target":[0,0,0],"distance":{{data.x}},"yaw":35,"pitch":18},"layers":[{"kind":"points","points":[[0,0,0]],"color":"#7fb2ff"}]}'
    const errsUnquoted = collectStaticSectionErrors(
      { section_id: 'sec-u', alias: 's2', kind: 'model_3d', title: 'U', content: unquoted, bind_status: 'bound' },
      { x: 3.0 },
      null,
      'deck-1',
    )
    expect(errsUnquoted).toEqual([])
  })

  test('bad frame value surfaces a section error instead of a blank view', () => {
    const badFrame = {
      data: {
        run: '43',
        distance: -5,
        points: [[0, 0, 0]],
      },
    }
    const errs = collectStaticSectionErrors(
      { section_id: 'sec-3d', alias: 's1', kind: 'model_3d', title: '3D', content: TEMPLATE, bind_status: 'bound' },
      badFrame,
      null,
      'deck-1',
    )
    expect(errs.length).toBe(1)
    expect(errs[0]).toContain('/camera/distance')

    const html = renderToStaticMarkup(
      createElement(DeckModel3dSection, {
        sectionId: 'sec-3d',
        template: TEMPLATE,
        data: badFrame,
        dataKey: null,
      }),
    )
    expect(html).toContain('data-deck-model3d-error')
    expect(html).toContain('data-deck-section-error')
    expect(html).toContain('/camera/distance')
  })

  test('computeSectionBindReport tracks no_frame, missing_key, bound, and static for model_3d', () => {
    const sec = makeSection()
    expect(computeSectionBindReport(sec, null).status).toBe('no_frame')
    expect(computeSectionBindReport(sec, { data: { run: '1' } }).status).toBe('missing_key')
    expect(
      computeSectionBindReport(sec, { data: { run: '1', distance: 4, points: [[0, 0, 0]] } }).status,
    ).toBe('bound')

    const staticSec = makeSection({
      content: JSON.stringify({
        v: 1,
        camera: { mode: 'perspective', target: [0, 0, 0], distance: 4, yaw: 0, pitch: 0 },
        layers: [{ kind: 'points', points: [[0, 0, 0]], color: '#7fb2ff' }],
      }),
    })
    expect(computeSectionBindReport(staticSec, null).status).toBe('static')
  })
})
