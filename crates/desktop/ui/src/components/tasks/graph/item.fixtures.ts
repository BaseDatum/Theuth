// Items and tasks for the item graph's tests and its dev fixture: built by hand, field for field as the engine sends them.
import type { Item, ItemCounts } from '@/rpc/bindings/method.tasks.output'
import type { Task } from '@/rpc/bindings/method.roster.output'

export const task = (id: string, over: Partial<Task> = {}): Task => ({
  accent: null,
  assign: {},
  attachments: [],
  blockers: [],
  blocks: [],
  brief: '',
  checkout: null,
  cost: null,
  cost_flag: null,
  created_by: 'user',
  created_ms: 0,
  done_when: null,
  external: [],
  graph: null,
  params: {},
  rounds: {},
  stage: null,
  tree: null,
  harness: null,
  home: null,
  id,
  key: null,
  item: null,
  next_wake_after_ms: null,
  no_progress_count: 0,
  owner: { type: 'user' },
  parent: null,
  priority: 'medium',
  project: 'p',
  resolved_blockers: [],
  reviewer: null,
  schedule: null,
  state: 'todo',
  thread: null,
  title: id,
  updated_ms: 0,
  where: null,
  ...over,
})

export const counts = (over: Partial<ItemCounts> = {}): ItemCounts => ({ backlog: 0, blocked: 0, cancelled: 0, doing: 0, done: 0, review: 0, todo: 0, ...over })

/** An open item named `name` (its id is `id`), with `edges` = [[blocker item id, how many]]: tasks in this item wait on tasks there. */
export const item = (id: string, name: string, over: Partial<Item> & { waitsOn?: [string, number][] } = {}): Item => {
  const { waitsOn = [], ...rest } = over
  return {
    id,
    key: null,
    name,
    outcome: `${name} outcome`,
    owner: { type: 'user' },
    project: 'p',
    status: 'moving',
    is_upkeep: false,
    closed_ms: null,
    created_ms: 0,
    counts: counts({ doing: 1, todo: 2 }),
    cross_item_edges: waitsOn.map(([to, count]) => ({ from: id, to, count })),
    depends_on: waitsOn.map(([to, count]) => ({ item: to, name: to, count })),
    blocks: [],
    events: [],
    tasks: [],
    waiting_on_you: [],
    ...rest,
  }
}
