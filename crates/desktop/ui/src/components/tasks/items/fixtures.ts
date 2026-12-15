// Builders for the items board's tests and its dev fixture: a task and an item with every wire field, the counts
// tallied from the tasks the way the engine does.

import type { Item, ItemCounts, ItemStatus, Task } from '@/rpc/bindings/method.tasks.output'
import { receiveComponent } from '@/rpc/bindings/receive'

export const task = (t: Partial<Task> & Pick<Task, 'id'>): Task =>
  receiveComponent('method.tasks.output.Task', {
    title: 't', brief: '', done_when: null, attachments: [], owner: { type: 'user' }, state: 'todo', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', resolved_blockers: [], item: null, ...t,
  })

export const tally = (tasks: readonly Task[]): ItemCounts => {
  const c: ItemCounts = { backlog: 0, todo: 0, doing: 0, review: 0, blocked: 0, done: 0, cancelled: 0 }
  for (const t of tasks) c[t.state]++
  return c
}

/** An item over `tasks` (their `item` field points back at it); counts follow the tasks unless given. */
export const item = (i: Partial<Item> & Pick<Item, 'id' | 'status'>, tasks: Task[] = []): Item => ({
  key: null,
  name: i.id,
  outcome: '',
  owner: { type: 'user' },
  project: null,
  is_upkeep: false,
  created_ms: 0,
  closed_ms: null,
  counts: tally(tasks),
  waiting_on_you: [],
  cross_item_edges: [],
  depends_on: [],
  blocks: [],
  events: [],
  ...i,
  tasks: tasks.map((t) => ({ ...t, item: i.id })),
})

export type { ItemStatus }
