import { disclosureKey } from '@/lib/tool-runs'
import type { Entry } from '@/store/sessions'
import type { Run } from './ToolRunCard'

/** One inner row produced by `foldRuns`: either a plain entry or a folded `Run`. */
export type ActivityItem = Entry | Run

/** Two or more consecutive non-prose activity items collapsed into one outer transcript row. */
export type ActivityGroup = { kind: 'activity'; items: ActivityItem[] }

export type FoldedItem = Entry | Run | ActivityGroup

export function isActivityGroup(item: FoldedItem): item is ActivityGroup {
  return !Array.isArray(item) && item.kind === 'activity'
}

export function firstEntry(item: ActivityItem | undefined): Entry | undefined {
  return Array.isArray(item) ? item[0] : item
}

export function activityEntries(items: readonly ActivityItem[]): Entry[] {
  const out: Entry[] = []
  for (const item of items) {
    if (Array.isArray(item)) out.push(...item)
    else out.push(item)
  }
  return out
}

/** Stable disclosure store key for an activity group, anchored on its first entry so streaming never resets it. */
export function activityKey(items: readonly ActivityItem[]): string {
  const first = firstEntry(items[0])
  return disclosureKey('activity', first ? (first.kind === 'tool' ? first.callId : first.id) : '')
}
