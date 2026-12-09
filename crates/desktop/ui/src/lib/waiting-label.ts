import type { WaitingItem } from '@/rpc/bindings/method.agent.output'

/** How many pending items a label names before it counts the rest as "+N more". */
const NAMED = 2

/** `due_ms` relative to `now` (both ms since epoch): `in 45 s`, `in 8 min`, `in 1 h 30 min`, `in 2 d`; `due now` once it is not in the future. */
export function relativeDue(dueMs: number, now: number): string {
  const seconds = Math.ceil((dueMs - now) / 1000)
  if (seconds <= 0) return 'due now'
  if (seconds < 60) return `in ${seconds} s`
  const minutes = Math.ceil(seconds / 60)
  if (minutes < 60) return `in ${minutes} min`
  const hours = Math.floor(minutes / 60)
  if (hours >= 24) return `in ${Math.floor(hours / 24)} d`
  const rest = minutes % 60
  return rest ? `in ${hours} h ${rest} min` : `in ${hours} h`
}

const named = (item: WaitingItem): string => item.label.trim() || item.id

/** What one pending item reads as: `reminder in 8 min`, `job j1 running`, `terminal open`, `child scout`, `reply from scout`. */
export function waitingItemLabel(item: WaitingItem, now: number): string {
  const when = typeof item.due_ms === 'number' ? ` ${relativeDue(item.due_ms, now)}` : ''
  switch (item.kind) {
    case 'reminder':
      return `reminder${when}`
    case 'schedule':
      return `schedule ${named(item)}${when}`
    case 'job':
      return `job ${named(item)} running`
    case 'terminal':
      return item.label.trim() ? `terminal ${item.label.trim()} open` : 'terminal open'
    case 'child':
      return `child ${named(item)}`
    case 'reply':
      return item.label.trim() ? `reply from ${item.label.trim()}` : 'reply'
  }
}

/**
 * The tooltip / accessible phrase for a session the engine reports `waiting`: the first two pending items, then
 * `+N more`. Bare `waiting` when the engine named nothing. Pure: `now` (ms since epoch) is passed in.
 */
export function waitingLabel(items: readonly WaitingItem[] | undefined, now: number): string {
  if (!items?.length) return 'waiting'
  const shown = items.slice(0, NAMED).map((i) => waitingItemLabel(i, now))
  const more = items.length - NAMED
  return `waiting: ${shown.join(', ')}${more > 0 ? ` +${more} more` : ''}`
}
