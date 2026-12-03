import * as Y from 'yjs'
import { describe, expect, test } from 'vitest'
import { SIZE } from './add'
import { KIND_ICON, KIND_NAME } from './canvas/cards/bodies'
import { fitsContent } from './canvas/fit'
import { BUDGETED } from './canvas/lod'
import { readBoard } from './canvas/model'
import { addCard, IN_PLACE } from './canvas/ops'
import { KIND_LABEL } from './OutlineView'

describe('236 P4 whiteboard model card', () => {
  test('model card kind metadata matches contract §8', () => {
    expect(IN_PLACE).not.toContain('model')
    expect(fitsContent({ kind: 'model' })).toBe(true)
    expect(BUDGETED).toContain('model')
    expect(KIND_LABEL.model).toBe('3D model')
    expect(KIND_NAME.model).toBe('3D model')
    expect(KIND_ICON.model).toBeDefined()
    expect(SIZE.model).toEqual([360, 320])
  })

  test('model card persists and reloads cleanly through Y.Doc', () => {
    const doc = new Y.Doc()
    const id = addCard(doc, {
      kind: 'model',
      x: 40,
      y: 60,
      w: 360,
      h: 320,
      title: 'Flange',
      source: { t: 'model', artifact: 'artifacts/flange.glb', view: 'iso', height: 320 },
    })

    const board = readBoard(doc)
    const loaded = board.cards[id]
    expect(loaded).toBeDefined()
    expect(loaded?.kind).toBe('model')
    expect(loaded?.versions).toHaveLength(1)
    expect(loaded?.versions[0]?.source).toEqual({
      t: 'model',
      artifact: 'artifacts/flange.glb',
      view: 'iso',
      height: 320,
    })
  })

  test('invalid model source (empty artifact or control chars) is ignored by tolerant reader', () => {
    const doc = new Y.Doc()
    const id = addCard(doc, {
      kind: 'model',
      x: 0,
      y: 0,
      w: 360,
      h: 320,
      title: 'Bad',
      source: { t: 'model', artifact: '   ' },
    })
    const board = readBoard(doc)
    expect(board.cards[id]?.versions).toEqual([])
  })
})
