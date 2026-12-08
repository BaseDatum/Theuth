// The shared look of an item: its status pill, the progress bar over its tasks and the one-line counts. Pure data, no
// React, so the items board and the item graph draw the same colours and say the same words.

import type { Item, ItemCounts, ItemStatus } from '@/rpc/bindings/method.tasks.output'

/** The pill of an item's status. The engine computes the status; the UI never infers it from the tasks. */
export const ITEM_STATUS: Record<ItemStatus, { label: 'Moving' | 'In review' | 'Waiting' | 'Ready' | 'Done'; colour: string }> = {
  moving: { label: 'Moving', colour: '#16a34a' },
  in_review: { label: 'In review', colour: '#2563eb' },
  waiting: { label: 'Waiting', colour: '#d97706' },
  ready: { label: 'Ready', colour: '#6b7280' },
  done: { label: 'Done', colour: '#a8a29e' },
}

/** The task states the bar draws, in bar order. `todo` reads "ready" (it is the next thing to pick up). */
export const SEGMENTS = [
  { key: 'doing', label: 'doing', colour: '#16a34a' },
  { key: 'review', label: 'review', colour: '#2563eb' },
  { key: 'blocked', label: 'blocked', colour: '#d97706' },
  { key: 'todo', label: 'ready', colour: '#9ca3af' },
] as const satisfies readonly { key: keyof ItemCounts; label: string; colour: string }[]

export type SegmentKey = (typeof SEGMENTS)[number]['key']

/** The bar's pieces: each non-zero state's share of the four drawn states (backlog, done and cancelled are outside the bar). */
export function segments(counts: ItemCounts): { key: SegmentKey; count: number; pct: number }[] {
  const total = SEGMENTS.reduce((n, s) => n + counts[s.key], 0)
  if (total === 0) return []
  return SEGMENTS.filter((s) => counts[s.key] > 0).map((s) => ({ key: s.key, count: counts[s.key], pct: (100 * counts[s.key]) / total }))
}

/** `2 doing · 1 review · 3 blocked · 4 ready`. */
export const countLine = (counts: ItemCounts): string => SEGMENTS.map((s) => `${counts[s.key]} ${s.label}`).join(' · ')

/**
 * The board's two groups: the open items (the engine's order, Upkeep last) and the done ones. Upkeep never closes, so it
 * stays in the open list whatever status it carries.
 */
export function splitItems(items: readonly Item[]): { open: Item[]; done: Item[] } {
  const done = items.filter((i) => !i.is_upkeep && i.status === 'done')
  const open = items.filter((i) => i.is_upkeep || i.status !== 'done')
  return { open: [...open.filter((i) => !i.is_upkeep), ...open.filter((i) => i.is_upkeep)], done }
}
