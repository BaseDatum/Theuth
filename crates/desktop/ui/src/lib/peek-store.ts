import { create } from 'zustand'
import type { Lens } from '@/lib/lens'

export type CrossSpaceTargetKind =
  | 'session'
  | 'note'
  | 'board'
  | 'whiteboard'
  | 'deck'
  | 'notebook'
  | 'source'
  | 'meeting'
  | 'artifact'
  | 'task'
  | 'knowledge'
  | 'terminal'

export type CrossSpaceTarget = {
  kind: CrossSpaceTargetKind
  id: string
  /** Target's project label, `null` for Unfiled, or `undefined` to resolve from local caches. */
  project?: string | null
  /** Optional display title for the Peek header. */
  title?: string
  /** Optional explicit href (preserves hash / search params like `?seq=` or `#block`). */
  href?: string
  /** Optional callback used to open normally (either in the current space or immediately after switching). */
  open?: () => unknown
}

export type PeekEntry = {
  target: CrossSpaceTarget & { project: string | null }
  href: string
  previousSpace: Lens
  matchingSpaces: Lens[]
}

export type PeekState = {
  peek: PeekEntry | null
  previousSpaceId: string | null
  previousSpaceName: string | null
  openPeek(entry: PeekEntry): void
  closePeek(): void
  setPreviousSpace(id: string | null, name?: string | null): void
}

export const usePeek = create<PeekState>()((set) => ({
  peek: null,
  previousSpaceId: null,
  previousSpaceName: null,
  openPeek: (peek) => set({ peek }),
  closePeek: () => set({ peek: null }),
  setPreviousSpace: (previousSpaceId, previousSpaceName = null) => set({ previousSpaceId, previousSpaceName }),
}))
