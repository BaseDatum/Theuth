// §8.6: all committed ink, rendered by perfect-freehand into SVG — free strokes in a world-space layer above the
// cards (inside React Flow's viewport transform), anchored strokes inside their card, scaled to its current size.
import { memo } from 'react'
import { useStore as useZustand } from 'zustand'
import { inkCss } from '../ink/colour'
import { lookOf } from '../ink/life'
import { MARKER_OPACITY, strokePath } from '../ink/render'
import { intersects, scaleOf } from './geom'
import { useCanvas, useCardInk, useCardMarks, useCardPinnedMarks, useViewReach } from './context'
import type { Board, Card, Id, Mark, Stroke } from './model'

const StrokePath = memo(function StrokePath({ stroke, dark, opacity, pinned }: { stroke: Stroke; dark: boolean; opacity: number; pinned: boolean }) {
  const o = opacity * (stroke.tool === 'marker' ? MARKER_OPACITY : 1)
  return <path d={strokePath(stroke)} fill={inkCss(stroke.colour, dark)} opacity={o} className={pinned ? 'pinned' : undefined} data-stroke={stroke.id} />
})

/** Strokes by anchor card ('' = free), oldest first: one pass over the ink map for all cards.
 *  Reuses previous per-card arrays when unchanged so untouched cards do not re-render. */
export function indexInk(ink: Board['ink'], prev?: ReadonlyMap<Id, Stroke[]>): Map<Id, Stroke[]> {
  const out = new Map<Id, Stroke[]>()
  for (const s of Object.values(ink)) {
    const k = s.card ?? ''
    const list = out.get(k)
    if (list) list.push(s)
    else out.set(k, [s])
  }
  for (const [k, list] of out) {
    list.sort((a, b) => a.at - b.at || (a.id < b.id ? -1 : 1))
    const old = prev?.get(k)
    if (old && old.length === list.length && old.every((s, i) => s === list[i])) out.set(k, old)
  }
  return out
}

/** All marks by anchor card ('' = free): one pass over marks, reusing unchanged per-card arrays. */
export function indexCardMarks(marks: Board['marks'], prev?: ReadonlyMap<Id, Mark[]>): Map<Id, Mark[]> {
  const out = new Map<Id, Mark[]>()
  for (const m of Object.values(marks)) {
    const k = m.card ?? ''
    const list = out.get(k)
    if (list) list.push(m)
    else out.set(k, [m])
  }
  if (prev) {
    for (const [k, list] of out) {
      const old = prev.get(k)
      if (old && old.length === list.length && old.every((m, i) => m === list[i])) out.set(k, old)
    }
  }
  return out
}

/** Pinned marks by anchor card ('' = free): one pass over marks, reusing unchanged per-card arrays. */
export function indexPinnedMarks(marks: Board['marks'], prev?: ReadonlyMap<Id, Mark[]>): Map<Id, Mark[]> {
  const out = new Map<Id, Mark[]>()
  for (const m of Object.values(marks)) {
    if (m.state !== 'pinned') continue
    const k = m.card ?? ''
    const list = out.get(k)
    if (list) list.push(m)
    else out.set(k, [m])
  }
  if (prev) {
    for (const [k, list] of out) {
      const old = prev.get(k)
      if (old && old.length === list.length && old.every((m, i) => m === list[i])) out.set(k, old)
    }
  }
  return out
}

function Paths({ strokes, board, view }: { strokes: Stroke[]; board: Board; view: { showAnswered: boolean; scrub: Record<Id, number> } }) {
  const { dark } = useCanvas()
  return (
    <>
      {strokes.map((s) => {
        const look = lookOf(board, s, view)
        return look.opacity > 0 ? <StrokePath key={s.id} stroke={s} dark={dark} opacity={look.opacity} pinned={look.pinned} /> : null
      })}
    </>
  )
}

/** "pinned" labels over pinned marks (the annotation style, §8.6); `card` null = free marks, in world space. */
function PinnedLabels({ board, card, labels }: { board: Board; card: Card | null; labels: Mark[] }) {
  if (labels.length === 0) return null
  return (
    <>
      {labels.map((m) => {
        const first = board.ink[m.strokes[0] ?? '']
        if (!first) return null
        const [sx, sy] = card ? scaleOf(first, card) : [1, 1]
        return (
          <text key={m.id} x={m.bb[0] * sx} y={m.bb[1] * sy - 4} className="wb-pin-label">
            pinned
          </text>
        )
      })}
    </>
  )
}

function FreeInkSvg({ strokes }: { strokes: Stroke[] }) {
  const { store, getBoard } = useCanvas()
  useCardMarks('')
  const labels = useCardPinnedMarks('')
  const viewReach = useViewReach()
  const showAnswered = useZustand(store, (s) => s.showAnswered)
  const scrub = useZustand(store, (s) => s.scrub)
  const board = getBoard()
  const visibleStrokes = viewReach ? strokes.filter((s) => intersects(s.bb, viewReach)) : strokes
  const visibleLabels = viewReach ? labels.filter((m) => intersects(m.bb, viewReach)) : labels
  if (visibleStrokes.length === 0 && visibleLabels.length === 0) return null
  return (
    <svg className="wb-ink" width={1} height={1} style={{ zIndex: 1_000_000 }} aria-hidden>
      <Paths strokes={visibleStrokes} board={board} view={{ showAnswered, scrub }} />
      <PinnedLabels board={board} card={null} labels={visibleLabels} />
    </svg>
  )
}

/** Free strokes, world coordinates; mounted in a ViewportPortal. */
export const FreeInk = memo(function FreeInk() {
  const strokes = useCardInk('')
  if (strokes.length === 0) return null
  return <FreeInkSvg strokes={strokes} />
})

function CardInkSvg({ card, strokes }: { card: Card; strokes: Stroke[] }) {
  const { store, getBoard } = useCanvas()
  useCardMarks(card.id)
  const labels = useCardPinnedMarks(card.id)
  const showAnswered = useZustand(store, (s) => s.showAnswered)
  const scrubVer = useZustand(store, (s) => s.scrub[card.id])
  const board = getBoard()
  const view = { showAnswered, scrub: scrubVer === undefined ? {} : { [card.id]: scrubVer } }
  return (
    <svg className="wb-ink" width={card.w} height={card.h} style={{ zIndex: 4 }} aria-hidden>
      {strokes.map((s) => {
        const [sx, sy] = scaleOf(s, card)
        return (
          <g key={s.id} transform={sx === 1 && sy === 1 ? undefined : `scale(${sx} ${sy})`}>
            <Paths strokes={[s]} board={board} view={view} />
          </g>
        )
      })}
      <PinnedLabels board={board} card={card} labels={labels} />
    </svg>
  )
}

/** A card's anchored strokes, card-local at capture size, scaled to the card's current size. */
export const CardInk = memo(function CardInk({ card }: { card: Card }) {
  const strokes = useCardInk(card.id)
  if (strokes.length === 0) return null
  return <CardInkSvg card={card} strokes={strokes} />
})
