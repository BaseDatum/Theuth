// What the items board shows of each item once the page's filters apply INSIDE items. Pure, no React.

import type { Task } from '@/rpc/bindings/method.tasks.output'
import type { Item, ItemCounts } from '@/rpc/bindings/method.tasks.output'
import { type BoardSearch, applyFilters, filterCount } from '../boardMemory'

/** One row of the board: the item, the tasks its expansion lists, and the counts its bar and count line draw. */
export type ItemRow = { item: Item; tasks: Task[]; counts: ItemCounts }

/** Whether an item matches an `?item=<id|key>` deep-link target (case-insensitive on id or key). */
export function matchesItemTarget(item: Pick<Item, 'id' | 'key'>, target: string): boolean {
  const needle = target.trim().toLowerCase()
  if (!needle) return false
  return item.id.toLowerCase() === needle || (item.key !== null && item.key !== undefined && item.key.toLowerCase() === needle)
}

/** Whether any filter narrows the tasks: the 242 chips, the machine pickers (`machine` homes, `engine` where it runs). */
export const filtering = (s: BoardSearch): boolean => filterCount(s) > 0 || s.machine !== undefined || s.engine !== undefined

/** Whether any filter OTHER than `item` narrows the tasks inside an item. */
const taskFiltering = (s: BoardSearch): boolean => filtering({ ...s, item: undefined })

/** The counts of `tasks` by state, as the engine tallies an item's. */
export function tally(tasks: readonly Task[]): ItemCounts {
  const c: ItemCounts = { backlog: 0, todo: 0, doing: 0, review: 0, blocked: 0, done: 0, cancelled: 0 }
  for (const t of tasks) c[t.state]++
  return c
}

/** Tasks that are not done or cancelled: the "open tasks" of the header line. */
export const openTasks = (c: ItemCounts): number => c.backlog + c.todo + c.doing + c.review + c.blocked

/**
 * The rows for `items` under the board's filters: each item's tasks go through `applyFilters` (the rule the board and the
 * list use), plus the Running-on machine, which the engine applies to the other views' query (`engine` narrows
 * `tasks_list`), not to `applyFilters`. While a filter is active the counts are recomputed from the filtered tasks, for
 * display only (the status pill stays the engine's), and an item left with no task is hidden. With no filter every item
 * shows, with the engine's own counts (the list still hides cancelled tasks unless the switch is on, like the other views). `byId`: every task, for the open-blocker rule.
 */
export function itemRows(items: readonly Item[], search: BoardSearch, byId: ReadonlyMap<string, Task>): ItemRow[] {
  const on = taskFiltering(search)
  const targetItem = search.item?.trim()
  const q = search.q?.trim().toLowerCase()
  return items.flatMap((item) => {
    if (targetItem && !matchesItemTarget(item, targetItem)) return []
    const itemMatchesQ =
      !!q &&
      (item.name.toLowerCase().includes(q) ||
        (item.key !== null && item.key !== undefined && item.key.toLowerCase().includes(q)))
    const baseTaskSearch = targetItem ? { ...search, item: undefined } : search
    const taskSearch = itemMatchesQ ? { ...baseTaskSearch, q: undefined } : baseTaskSearch
    const tasks = applyFilters(item.tasks, taskSearch, byId).filter((t) => search.engine === undefined || t.where === search.engine)
    if (on && tasks.length === 0 && !itemMatchesQ && !targetItem) return []
    return [{ item, tasks, counts: on ? tally(tasks) : item.counts }]
  })
}
