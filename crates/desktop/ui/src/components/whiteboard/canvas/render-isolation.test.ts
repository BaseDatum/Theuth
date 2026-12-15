// Render-isolation guarantees for the whiteboard canvas:
// 1. A single card's content update (source/versions/title) must NOT rebuild React Flow FlowNodes or re-render sibling cards.
// 2. Live board slice selectors must isolate unrelated card updates.
import '../../settings/test-dom'
import { act, createElement as h, Profiler } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as Y from 'yjs'
import type { CanvasHost } from './api'
import { nodesOf } from './binding'
import Canvas, { cardsDiff, isContentOnlyBoardChange } from './Canvas'
import * as ctxMod from './context'
import { indexCardMarks } from './InkLayer'
import { mkBoard, mkCard } from './fixtures/testing'
import type { Board, Mark } from './model'
import { addCard, setSticky } from './ops'
import { createWhiteboardStore } from './store'
import { useBoardSelector } from './useBoard'
import { freshInkSignature } from '../WhiteboardView'

const HOST: CanvasHost = {
  doc: 'wb-iso',
  blobUrl: async () => null,
  blobPut: async () => {},
  capture: async () => null,
  describePoint: async () => null,
  liveBudget: 8,
}

let root: Root
let el: HTMLDivElement

beforeEach(() => {
  Element.prototype.setPointerCapture ??= () => {}
  el = document.createElement('div')
  document.body.append(el)
  root = createRoot(el)
})

afterEach(() => {
  act(() => root.unmount())
  el.remove()
  vi.restoreAllMocks()
})

describe('whiteboard render isolation', () => {
  it('nodesOf preserves FlowNode identity when only a card’s content (versions/title) changes', () => {
    const a1 = mkCard('a', 10, 20, 220, 150, { title: 'Before', versions: [{ source: { t: 'sticky', text: 'v1' }, at: 1, by: 'owner' }] })
    const b1 = mkCard('b', 300, 20, 220, 150, { title: 'Other' })
    const board1 = mkBoard({ cards: [a1, b1] })
    const nodes1 = nodesOf(board1, { selection: [] })
    const prev = new Map(nodes1.map((n) => [n.id, n]))

    const a2 = { ...a1, title: 'After', versions: [{ source: { t: 'sticky' as const, text: 'v2' }, at: 2, by: 'owner' as const }] }
    const board2 = { ...board1, cards: { ...board1.cards, a: a2 } }
    const nodes2 = nodesOf(board2, { selection: [] }, prev)

    expect(nodes2.find((n) => n.id === 'a')).toBe(nodes1.find((n) => n.id === 'a'))
    expect(nodes2.find((n) => n.id === 'b')).toBe(nodes1.find((n) => n.id === 'b'))
  })

  it('updating a single card’s source re-renders ONLY that card (0 sibling renders, 0 Canvas/ReactFlow node rebuilds)', async () => {
    const doc = new Y.Doc()
    const ids: string[] = []
    for (let i = 0; i < 12; i++) {
      ids.push(
        addCard(doc, {
          kind: 'sticky',
          title: `Sticky ${i}`,
          x: (i % 4) * 260,
          y: Math.floor(i / 4) * 200,
          w: 220,
          h: 150,
          source: { t: 'sticky', text: `Initial text ${i}` },
        }),
      )
    }

    const store = createWhiteboardStore()
    const cardRenders = new Map<string, number>()
    const origUseCardLod = ctxMod.useCardLod
    vi.spyOn(ctxMod, 'useCardLod').mockImplementation((id) => {
      cardRenders.set(id, (cardRenders.get(id) ?? 0) + 1)
      return origUseCardLod(id)
    })

    let profilerCommits = 0
    await act(async () => {
      root.render(
        h(
          Profiler,
          {
            id: 'canvas-iso',
            onRender: () => {
              profilerCommits++
            },
          },
          h(Canvas, { provider: { doc } as never, store, host: HOST }),
        ),
      )
    })
    // Allow React Flow's onInit + initial LOD pass to settle before measuring single-card update isolation.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })

    // Clear initial mount counts
    cardRenders.clear()
    profilerCommits = 0

    // Mutate ONLY card 0's sticky text (card 0 sits at (0,0) so it is live even in jsdom)
    const target = ids[0]!
    await act(async () => {
      setSticky(doc, target, 'Updated text only on card 0')
    })

    // Exactly the updated card rendered (and rendered once); every sibling had 0 renders
    expect(cardRenders.get(target)).toBe(1)
    for (const id of ids) {
      if (id !== target) expect(cardRenders.get(id) ?? 0).toBe(0)
    }
    // Single isolated commit (no double-commit from Inner -> useEffect -> setNodes)
    expect(profilerCommits).toBe(1)
    // And the DOM actually reflects the new text (behavior preserved!)
    const targetEl = el.querySelector(`[data-card="${target}"]`)
    expect(targetEl?.textContent).toContain('Updated text only on card 0')
  })

  it('useBoardSelector skips re-renders when unrelated cards change', async () => {
    const doc = new Y.Doc()
    const a = addCard(doc, { kind: 'sticky', title: 'A', x: 0, y: 0, w: 200, h: 120, source: { t: 'sticky', text: 'a' } })
    const b = addCard(doc, { kind: 'sticky', title: 'B', x: 240, y: 0, w: 200, h: 120, source: { t: 'sticky', text: 'b' } })
    let renders = 0
    function Watcher() {
      renders++
      const title = useBoardSelector({ doc } as never, (board) => board.cards[a]?.title ?? '')
      return h('span', { 'data-watch': '' }, title)
    }
    await act(async () => {
      root.render(h(Watcher))
    })
    expect(renders).toBe(1)
    await act(async () => {
      setSticky(doc, b, 'b updated')
    })
    expect(renders).toBe(1)
    await act(async () => {
      doc.transact(() => {
        ;(doc.getMap<Y.Map<unknown>>('cards').get(a))?.set('title', 'A2')
      })
    })
    expect(renders).toBe(2)
    expect(el.querySelector('[data-watch]')?.textContent).toBe('A2')
  })

  it('indexCardMarks structurally shares untouched per-card mark lists when another card’s mark changes', () => {
    const m1: Mark = { id: 'm1', strokes: ['s1'], card: 'c1', ver: 1, bb: [0, 0, 10, 10], state: 'sent', sent_at: 1, by: 'owner' }
    const m2: Mark = { id: 'm2', strokes: ['s2'], card: 'c2', ver: 1, bb: [0, 0, 10, 10], state: 'sent', sent_at: 2, by: 'owner' }
    const mf: Mark = { id: 'mf', strokes: ['sf'], bb: [0, 0, 10, 10], state: 'sent', sent_at: 3, by: 'owner' }
    const idx1 = indexCardMarks({ m1, m2, mf })
    const m1Next: Mark = { ...m1, state: 'pinned' }
    const idx2 = indexCardMarks({ m1: m1Next, m2, mf }, idx1)
    expect(idx2.get('c1')).not.toBe(idx1.get('c1'))
    expect(idx2.get('c2')).toBe(idx1.get('c2'))
    expect(idx2.get('')).toBe(idx1.get(''))
  })

  it('freshInkSignature stays stable when an already-superseded card receives further versions', () => {
    const v1 = { source: { t: 'sticky' as const, text: 'v1' }, at: 1, by: 'owner' as const }
    const v2 = { source: { t: 'sticky' as const, text: 'v2' }, at: 2, by: 'session:s1' as const }
    const v3 = { source: { t: 'sticky' as const, text: 'v3' }, at: 3, by: 'session:s1' as const }
    const c1 = mkCard('c1', 0, 0, 200, 140, { versions: [v1] })
    const s1 = {
      id: 's1',
      pts: new Uint8Array(6),
      n: 1,
      o: [0, 0] as [number, number],
      bb: [0, 0, 10, 10] as [number, number, number, number],
      tool: 'pen' as const,
      colour: 'ink' as const,
      width: 2,
      p: 0 as const,
      at: 1,
      by: 'owner' as const,
      card: 'c1',
      ver: 1,
      cs: [200, 140] as [number, number],
    }
    const b1 = mkBoard({ cards: [c1], ink: [s1] })
    const b2 = mkBoard({ cards: [{ ...c1, versions: [v1, v2] }], ink: [s1] })
    const b3 = mkBoard({ cards: [{ ...c1, versions: [v1, v2, v3] }], ink: [s1] })
    // v1 -> v2 supersedes s1 (signature must change so tray updates)
    expect(freshInkSignature(b2)).not.toBe(freshInkSignature(b1))
    // v2 -> v3 leaves s1 superseded (signature must stay identical so WhiteboardShell does NOT re-render)
    expect(freshInkSignature(b3)).toBe(freshInkSignature(b2))
  })

  it('isContentOnlyBoardChange classifies pure content edits vs geometry/ink/link/frame/meta edits', () => {
    const c1 = mkCard('c1', 0, 0, 200, 140)
    const c2 = mkCard('c2', 300, 0, 200, 140)
    const base = mkBoard({ cards: [c1, c2] })

    // Pure content update (new version on c1, same geometry/links/frames/ink/marks/meta) -> content-only
    const contentEdited: Board = {
      ...base,
      cards: {
        ...base.cards,
        c1: { ...c1, title: 'Updated title', versions: [...c1.versions, { source: { t: 'sticky', text: 'v2' }, at: 2, by: 'session:s1' }] },
      },
    }
    expect(isContentOnlyBoardChange(base, contentEdited, cardsDiff(base.cards, contentEdited.cards))).toBe(true)

    // Geometry move -> NOT content-only (must flush immediately)
    const moved: Board = { ...base, cards: { ...base.cards, c1: { ...c1, x: 40 } } }
    expect(isContentOnlyBoardChange(base, moved, cardsDiff(base.cards, moved.cards))).toBe(false)

    // Adding a card -> NOT content-only
    const added: Board = { ...base, cards: { ...base.cards, c3: mkCard('c3', 600, 0, 200, 140) } }
    expect(isContentOnlyBoardChange(base, added, cardsDiff(base.cards, added.cards))).toBe(false)

    // New ink stroke -> NOT content-only
    const inked: Board = { ...base, ink: { ...base.ink } }
    expect(isContentOnlyBoardChange(base, inked, cardsDiff(base.cards, inked.cards))).toBe(false)

    // Meta change (e.g. bg or focus) -> NOT content-only
    const metaChanged: Board = { ...base, meta: { ...base.meta, bg: 'dots' } }
    expect(isContentOnlyBoardChange(base, metaChanged, cardsDiff(base.cards, metaChanged.cards))).toBe(false)
  })
})
