// Shared, stable things the node and edge renderers read (React Flow node data stays small: the card object only).
// Dynamic per-canvas state (board, lod, spot, ink indexes) lives in a fine-grained zustand store (`live`) so nodes
// subscribe only to their own slice and memoization stays intact across board/selection/LOD updates.
import { createContext, useContext } from 'react'
import type * as Y from 'yjs'
import { useStore as useZustand } from 'zustand'
import { createStore, type StoreApi } from 'zustand/vanilla'
import type { Lens } from '@/lib/lens'
import type { CanvasHost } from './api'
import type { Lod } from './lod'
import type { Board, Box, Card, Frame, Id, Mark, Stroke } from './model'
import type { PenMessage } from './penRelay'
import type { WbStore } from './store'

export type CanvasLiveState = {
  board: Board
  /** True when the board holds at least one card (avoids scanning keys in selectors). */
  hasCards: boolean
  /** Active non-archived placeholder cards (structurally shared; empty singleton when none). */
  placeholders: readonly Card[]
  lod: Record<Id, Lod>
  /** Off-reach non-live cards reduced to a lightweight shell (recomputed on move end, never per frame). */
  culled: Record<Id, true>
  /** Cards currently carrying an anchored overlay (e.g. reply bubble). */
  anchored: Record<Id, true>
  spot: Id | null
  /** Strokes by anchor card ('' = free), oldest first; structurally shared per card. */
  inkByCard: ReadonlyMap<Id, Stroke[]>
  /** All marks by anchor card ('' = free); structurally shared per card so mark changes isolate to their card. */
  marksByCard: ReadonlyMap<Id, Mark[]>
  /** Pinned marks by anchor card ('' = free); structurally shared per card. */
  pinnedByCard: ReadonlyMap<Id, Mark[]>
  /** Settled 1.5× viewport box in world space (updated on init/moveEnd, never per frame) for free-ink culling. */
  viewReach: Box | null
}

export function createCanvasLiveStore(initial: CanvasLiveState): StoreApi<CanvasLiveState> {
  return createStore<CanvasLiveState>(() => initial)
}

export type CanvasCtx = {
  doc: Y.Doc
  store: WbStore
  host: CanvasHost
  dark: boolean
  readOnly: boolean
  /** Current workspace lens (subscribed once on Canvas instead of per-card). */
  activeLens: Lens
  /** Live page frames by card (for describe-point captions); stable Map reference. */
  frames: Map<Id, HTMLIFrameElement>
  /** Fine-grained store for dynamic canvas state. */
  live: StoreApi<CanvasLiveState>
  /** Imperative read of the latest board (for event handlers without subscribing to board updates). */
  getBoard(): Board
  /** Owner actions that need canvas state (stable callbacks). */
  enter(id: Id | null): void
  open(id: Id): void
  /** After an owner write that must be one undo step. */
  stopCapturing(): void
  /** A relayed pen message from `card`'s page, in the frame's CSS px. */
  penFromPage(card: Id, m: PenMessage): void
}

export const Ctx = createContext<CanvasCtx | null>(null)

export function useCanvas(): CanvasCtx {
  const c = useContext(Ctx)
  if (!c) throw new Error('whiteboard canvas context missing')
  return c
}

const NO_STROKES: Stroke[] = []
const NO_MARKS: Mark[] = []

export function useCardLod(id: Id): Lod {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.lod[id] ?? 'chip')
}

export function useCardCulled(id: Id): boolean {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.culled[id] === true)
}

export function useIsAnchored(id: Id): boolean {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.anchored[id] === true)
}

export function useIsSpot(id: Id): boolean {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.spot === id)
}

export function useCardInk(id: Id): Stroke[] {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.inkByCard.get(id) ?? NO_STROKES)
}

export function useCardMarks(id: Id): Mark[] {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.marksByCard.get(id) ?? NO_MARKS)
}

export function useCardPinnedMarks(id: Id): Mark[] {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.pinnedByCard.get(id) ?? NO_MARKS)
}

export function useViewReach(): Box | null {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.viewReach)
}

export function useBoardCard(id: Id): Card | undefined {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.board.cards[id])
}

export function useBoardFrame(id: Id): Frame | undefined {
  const { live } = useCanvas()
  return useZustand(live, (s) => s.board.frames[id])
}

export function useFramePreset(frameId: Id | undefined): Frame['preset'] {
  const { live } = useCanvas()
  return useZustand(live, (s) => (frameId ? s.board.frames[frameId]?.preset : undefined))
}

export function useHasFrameMembers(frameId: Id): boolean {
  const { live } = useCanvas()
  return useZustand(live, (s) => {
    for (const c of Object.values(s.board.cards)) {
      if (c.frame === frameId && c.state !== 'archived') return true
    }
    return false
  })
}
