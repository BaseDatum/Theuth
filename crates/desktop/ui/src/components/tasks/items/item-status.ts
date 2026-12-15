// The shared look of an item: its status pill, the progress bar over its tasks and the one-line counts. Pure data, no
// React, so the items board and the item graph draw the same colours and say the same words. Colours are theme tokens
// (`var(--…)` strings, light and dark alike), never literals; `tasks/theme-tokens.guard.test.ts` keeps it so.

import type { Item, ItemCounts, ItemStatus } from '@/rpc/bindings/method.tasks.output'

/** A tinted wash of a token colour (a pill's fill, a border): `pct` percent of it over transparent. */
export const tint = (colour: string, pct: number): string => `color-mix(in srgb, ${colour} ${pct}%, transparent)`

/** The pill of an item's status. The engine computes the status; the UI never infers it from the tasks. */
export const ITEM_STATUS: Record<ItemStatus, { label: 'Moving' | 'In review' | 'Waiting' | 'Blocked' | 'Ready' | 'Done'; colour: string }> = {
  moving: { label: 'Moving', colour: 'var(--status-success-fg)' },
  in_review: { label: 'In review', colour: 'var(--status-info-fg)' },
  waiting: { label: 'Waiting', colour: 'var(--status-warning-fg)' },
  blocked: { label: 'Blocked', colour: 'var(--status-danger-fg)' },
  ready: { label: 'Ready', colour: 'var(--muted-foreground)' },
  done: { label: 'Done', colour: 'var(--fg-tertiary)' },
}

/** The task states the bar draws, in bar order. `todo` reads "ready" (it is the next thing to pick up). */
export const SEGMENTS = [
  { key: 'doing', label: 'doing', colour: 'var(--status-success-fg)' },
  { key: 'review', label: 'review', colour: 'var(--status-info-fg)' },
  { key: 'blocked', label: 'blocked', colour: 'var(--status-warning-fg)' },
  { key: 'todo', label: 'ready', colour: 'var(--fg-tertiary)' },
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
