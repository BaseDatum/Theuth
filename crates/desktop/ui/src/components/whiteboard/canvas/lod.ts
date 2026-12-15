// §8.5 level of detail: live ≥ 240 px on screen and within the view ± 0.25 screen (1.5× view); snapshot otherwise when
// one exists; chip below 60 px or with no snapshot. At most `budget` live heavy cards (pages, terminals, views, decks,
// notes, diagrams, diffs, sessions); a live page nobody entered for 30 s is demoted to its snapshot unless pinned.
// `web` is never live on the canvas (§12.6).
import { intersects } from './geom'
import type { Box, Card, CardKind, Id } from './model'

export type Lod = 'live' | 'snapshot' | 'chip'

export const LIVE_PX = 240
export const CHIP_PX = 60
export const IDLE_MS = 30_000
/** Kinds whose live view is costly (iframe, terminal, app route, deck, editor, diagram, diff, session) and budgeted. */
export const BUDGETED: readonly CardKind[] = ['page', 'terminal', 'view', 'deck', 'note', 'diagram', 'diff', 'session', 'model']
/**
 * Kinds whose live view is plain DOM (or SVG) that should remain legible from the chip threshold up (60 px),
 * so a sticky or diagram reads at zoom 1 instead of collapsing to a chip below 240 px.
 */
export const CHEAP: readonly CardKind[] = ['sticky', 'excerpt', 'diagram', 'image']

/** The view grown by 0.25 screens on every side (1.5× the view in each dimension). */
export const reach = (view: Box): Box => [view[0] - view[2] * 0.25, view[1] - view[3] * 0.25, view[2] * 1.5, view[3] * 1.5]

/** The LOD a card would have on its own, before the budget. */
export function naturalLod(card: Pick<Card, 'kind' | 'x' | 'y' | 'w' | 'h' | 'snap' | 'placeholder'>, zoom: number, view: Box): Lod {
  const px = card.w * zoom
  const hasSnap = card.snap !== undefined
  if (card.placeholder !== undefined) return 'live' // the shimmer is cheap
  if (px < CHIP_PX) return 'chip'
  const min = CHEAP.includes(card.kind) ? CHIP_PX : LIVE_PX
  if (card.kind !== 'web' && px >= min && intersects([card.x, card.y, card.w, card.h], reach(view))) return 'live'
  return hasSnap ? 'snapshot' : 'chip'
}

export type LodState = {
  /** card → ms when it last became live or was entered */
  since: Record<Id, number>
  /** pages demoted for idling; cleared when entered or when they leave the live zone */
  demoted: Record<Id, true>
}

export const emptyLodState = (): LodState => ({ since: {}, demoted: {} })

/**
 * LODs for all cards with the budget applied. Candidates for a budgeted live slot are ranked: the entered card, pinned
 * cards, then the largest on screen. Returns the LODs and the next state (pure).
 */
export function assignLod(
  cards: readonly Card[],
  o: { zoom: number; view: Box; budget: number; entered: Id | null; now: number; state: LodState },
): { lod: Record<Id, Lod>; state: LodState } {
  const lod: Record<Id, Lod> = {}
  const since: Record<Id, number> = {}
  const demoted: Record<Id, true> = {}
  const fallback = (c: Card): Lod => (c.snap ? 'snapshot' : 'chip')
  const budgeted: Card[] = []
  for (const c of cards) {
    const n = naturalLod(c, o.zoom, o.view)
    if (n === 'live' && BUDGETED.includes(c.kind) && c.placeholder === undefined) budgeted.push(c)
    else lod[c.id] = n
  }
  const rank = (c: Card) => (c.id === o.entered ? 3e12 : 0) + (c.pin ? 2e12 : 0) + c.w * c.h
  budgeted.sort((a, b) => rank(b) - rank(a))
  let used = 0
  for (const c of budgeted) {
    const entered = c.id === o.entered
    const start = entered ? o.now : (o.state.since[c.id] ?? o.now)
    const idle = !entered && !c.pin && c.kind === 'page' && c.snap !== undefined && o.now - start >= IDLE_MS
    if (!entered && (o.state.demoted[c.id] || idle)) {
      demoted[c.id] = true
      lod[c.id] = fallback(c)
      continue
    }
    if (used >= o.budget && !entered) {
      lod[c.id] = fallback(c)
      continue
    }
    used++
    lod[c.id] = 'live'
    since[c.id] = start
  }
  return { lod, state: { since, demoted } }
}

export type CullFlags = {
  lod: Lod
  entered?: boolean
  selected?: boolean
  spot?: boolean
  anchored?: boolean
}

/**
 * Whether an off-reach card should render as a lightweight shell (frame + title only, no body/observers/snapshot).
 * Never culls live cards, cards within `reach(view)`, unmeasured viewports, or cards that are entered, selected,
 * spotlit, anchored (e.g. reply bubble), or awaiting auto-fit measurement (`card.fit`).
 */
export function culled(
  card: Pick<Card, 'x' | 'y' | 'w' | 'h' | 'fit' | 'placeholder'>,
  view: Box,
  flags: CullFlags,
): boolean {
  if (view[2] <= 0 || view[3] <= 0) return false
  if (flags.lod === 'live' || card.placeholder !== undefined || card.fit) return false
  if (flags.entered || flags.selected || flags.spot || flags.anchored) return false
  return !intersects([card.x, card.y, card.w, card.h], reach(view))
}

/**
 * Advance `prev` culled-map one bounded step toward `target` so zooming across hundreds of cards spreads
 * mount/unmount work across animation frames instead of blocking one frame with a >50 ms long task.
 * Urgent cards (entered, live, selected, spot, anchored) always uncull in the first batch; remaining cards
 * uncull nearest-to-viewport-center first.
 */
export function stepCullBatch(
  prev: Readonly<Record<Id, true>>,
  target: Readonly<Record<Id, true>>,
  cards: readonly Pick<Card, 'id' | 'x' | 'y' | 'w' | 'h'>[],
  view: Box,
  urgent: ReadonlySet<Id>,
  batchSize = 48,
): { next: Record<Id, true>; done: boolean } {
  const toUncull: Id[] = []
  const toCull: Id[] = []
  for (const id of Object.keys(prev)) {
    if (!target[id]) toUncull.push(id)
  }
  for (const id of Object.keys(target)) {
    if (!prev[id]) toCull.push(id)
  }
  if (toUncull.length + toCull.length <= batchSize) {
    return { next: { ...target }, done: true }
  }
  const next: Record<Id, true> = { ...prev }
  // 1. Always uncull urgent cards immediately
  let remaining = batchSize
  const deferredUncull: Id[] = []
  for (const id of toUncull) {
    if (urgent.has(id)) {
      delete next[id]
      if (remaining > 0) remaining--
    } else {
      deferredUncull.push(id)
    }
  }
  // 2. Uncull closest-to-viewport-center cards up to budget
  if (deferredUncull.length > 0 && remaining > 0) {
    if (deferredUncull.length > remaining) {
      const cx = view[0] + view[2] / 2
      const cy = view[1] + view[3] / 2
      const byId = new Map<Id, Pick<Card, 'x' | 'y' | 'w' | 'h'>>()
      for (const c of cards) byId.set(c.id, c)
      deferredUncull.sort((a, b) => {
        const ca = byId.get(a)
        const cb = byId.get(b)
        const da = ca ? (ca.x + ca.w / 2 - cx) ** 2 + (ca.y + ca.h / 2 - cy) ** 2 : Infinity
        const db = cb ? (cb.x + cb.w / 2 - cx) ** 2 + (cb.y + cb.h / 2 - cy) ** 2 : Infinity
        return da - db
      })
    }
    const take = Math.min(remaining, deferredUncull.length)
    for (let i = 0; i < take; i++) delete next[deferredUncull[i]!]
    remaining -= take
  }
  // 3. Cull off-reach cards (cheap unmounts) up to 2× remaining budget
  const cullTake = Math.min(Math.max(remaining * 2, Math.floor(batchSize / 2)), toCull.length)
  for (let i = 0; i < cullTake; i++) next[toCull[i]!] = true

  const done =
    deferredUncull.length <= Math.max(0, batchSize - (toUncull.length - deferredUncull.length)) &&
    cullTake >= toCull.length
  return { next, done }
}
