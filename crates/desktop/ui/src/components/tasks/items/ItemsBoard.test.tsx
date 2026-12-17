import '../../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Item, ItemWaiting, Task } from '@/rpc/bindings/method.tasks.output'
import { readTopic } from '@/rpc/topics'
import { dispatch } from '@/store/sessions'
import type { BoardSearch } from '../boardMemory'
import { item, task } from './fixtures'

notifyManager.setScheduler(queueMicrotask)

// The items board against a mocked engine: `item_list(filter) -> Item[]`, `task_update(id, { item })`. Nothing here reaches a real engine.
const engine = vi.hoisted(() => ({ itemList: vi.fn(), taskUpdate: vi.fn(), toastError: vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({ item_list: engine.itemList, task_update: engine.taskUpdate }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: engine.toastError }) }))
// The real `queries` pulls the whole task page; the board only needs its key.
vi.mock('../queries', () => ({ keys: { tasks: ['tasks'] } }))

const { ItemsBoard } = await import('./ItemsBoard')

const agent = (name: string) => ({ type: 'agent', name }) as const
const waiting = (t: Task): ItemWaiting => ({ head: 'Review it', key: `review:${t.id}`, kind: 'review', since_ms: 0, task: t.id, title: t.title }) as ItemWaiting

const ta = task({ id: 'ta1', title: 'Doing the parser', state: 'doing', owner: agent('eng') })
const tb = task({ id: 'ta2', title: 'Reviewing the parser', state: 'review', owner: agent('eng'), project: 'sre' })
const tc = task({ id: 'ta3', title: 'Waiting on a key', state: 'blocked', owner: { type: 'user' } })
const td = task({ id: 'ta4', title: 'Next up', state: 'todo', owner: agent('qa') })
const te = task({ id: 'tb1', title: 'Rotate the logs', state: 'todo', owner: agent('ops') })
const tf = task({ id: 'tc1', title: 'Shipped long ago', state: 'done' })

const ITEMS: Item[] = [
  item({ id: 'i-upkeep', name: 'Upkeep', is_upkeep: true, outcome: 'Everything that keeps the lights on', status: 'ready' }, [te]),
  item({ id: 'i-tools', name: 'Tool profiles', outcome: 'Every agent runs on a profile', status: 'moving', waiting_on_you: [waiting(tc)] }, [ta, tb, tc, td]),
  item({ id: 'i-old', name: 'Old migration', outcome: 'Finished', status: 'done', closed_ms: 5 }, [tf]),
  item({ id: 'i-quiet', name: 'Quiet one', outcome: 'Nothing to do yet', status: 'in_review' }, []),
]

let unmount = async () => {}
let qc: QueryClient
async function mount(search: BoardSearch = {}, project = '') {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const renderTask = (t: Task, x: { liProps: object; actions: unknown }) =>
    h('li', { key: t.id, 'data-task-id': t.id, ...x.liProps }, h('a', { href: `/tasks/${t.id}` }, t.title), x.actions as never)
  const byId = new Map(ITEMS.flatMap((i) => i.tasks).map((t) => [t.id, t]))
  await act(async () =>
    root.render(h(QueryClientProvider, { client: qc }, h(ItemsBoard, { search, project, byId, renderTask: renderTask as never }))),
  )
  unmount = () => act(async () => root.unmount())
  return host
}
const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))))

beforeEach(() => {
  engine.itemList.mockReset().mockImplementation(async () => ITEMS)
  engine.taskUpdate.mockReset().mockImplementation(async (id: string) => ({ id }))
  engine.toastError.mockReset()
})
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

const rows = (host: Element) => [...host.querySelectorAll<HTMLElement>('[data-item-id]')]
const row = (host: Element, id: string) => host.querySelector<HTMLElement>(`[data-item-id="${id}"]`)!
const slot = (el: Element, s: string) => el.querySelector(`[data-slot="${s}"]`)
const toggle = (host: Element, id: string) => row(host, id).querySelector<HTMLButtonElement>('button[aria-expanded]')!
const click = (el: Element) => act(async () => void (el as HTMLElement).click())
const names = (host: Element) => rows(host).map((r) => slot(r, 'name')?.textContent)

test('a row shows the item name, outcome and the engine status as a pill', async () => {
  const host = await mount()
  const tools = row(host, 'i-tools')
  expect(slot(tools, 'name')?.textContent).toBe('Tool profiles')
  expect(slot(tools, 'outcome')?.textContent).toBe('Every agent runs on a profile')
  expect(slot(tools, 'status')?.textContent).toBe('Moving')
  expect(slot(row(host, 'i-upkeep'), 'status')?.textContent).toBe('Ready')
  expect(slot(row(host, 'i-quiet'), 'status')?.textContent).toBe('In review')
  // The pill carries the status colour, not a status inferred from the tasks (the quiet item has none).
  expect((slot(tools, 'status') as HTMLElement).style.color).toBe('var(--status-success-fg)')
})

test('the done status reads Done', async () => {
  const host = await mount()
  await click(host.querySelector('[data-section="done"] button')!)
  expect(slot(row(host, 'i-old'), 'status')?.textContent).toBe('Done')
})

test('the bar draws one segment per non-empty open state and the count line says the counts', async () => {
  const host = await mount()
  const tools = row(host, 'i-tools')
  expect([...tools.querySelectorAll<HTMLElement>('[data-segment]')].map((s) => [s.dataset.segment, s.style.width])).toEqual([
    ['doing', '25%'],
    ['review', '25%'],
    ['blocked', '25%'],
    ['todo', '25%'],
  ])
  expect(slot(tools, 'counts')?.textContent).toBe('1 doing · 1 review · 1 blocked · 1 ready')
  expect(row(host, 'i-quiet').querySelectorAll('[data-segment]').length).toBe(0)
  expect(slot(row(host, 'i-upkeep'), 'counts')?.textContent).toBe('0 doing · 0 review · 0 blocked · 1 ready')
})

test("'N waiting on you' shows only when the engine lists something waiting", async () => {
  const host = await mount()
  expect(slot(row(host, 'i-tools'), 'waiting-on-you')?.textContent).toBe('1 waiting on you')
  expect(slot(row(host, 'i-upkeep'), 'waiting-on-you')).toBeNull()
  expect(host.querySelectorAll('[data-slot="waiting-on-you"]').length).toBe(1)
})

test('the header line counts the open items and their open tasks', async () => {
  const host = await mount()
  expect(slot(host, 'header')?.textContent).toBe('3 items · 5 open tasks')
})

test('Upkeep is last among the open items, whatever order the engine answers in', async () => {
  const host = await mount()
  expect(names(host).slice(0, 3)).toEqual(['Tool profiles', 'Quiet one', 'Upkeep'])
})

test('done items fold into a collapsed Done section with their count, outside the open list', async () => {
  const host = await mount()
  const fold = host.querySelector('[data-section="done"]')!
  expect(fold.querySelector('button')?.textContent).toContain('Done')
  expect(fold.querySelector('button')?.textContent).toContain('1')
  expect(fold.querySelector('button')?.getAttribute('aria-expanded')).toBe('false')
  expect(fold.querySelector('[data-item-id]')).toBeNull()
  expect(names(host)).not.toContain('Old migration')
  await click(fold.querySelector('button')!)
  expect([...fold.querySelectorAll('[data-slot="name"]')].map((n) => n.textContent)).toEqual(['Old migration'])
})

test('Upkeep never folds into Done, even when it carries a done status', async () => {
  engine.itemList.mockImplementation(async () => [item({ id: 'u', name: 'Upkeep', is_upkeep: true, status: 'done' }, []), ITEMS[1]!])
  const host = await mount()
  expect(host.querySelector('[data-section="done"]')).toBeNull()
  expect(names(host)).toEqual(['Tool profiles', 'Upkeep'])
})

test('a row is a button with aria-expanded; opening it lists the item tasks, closing hides them', async () => {
  const host = await mount()
  const btn = toggle(host, 'i-tools')
  expect(btn.getAttribute('aria-expanded')).toBe('false')
  expect(host.querySelector('[data-task-id]')).toBeNull()
  await click(btn)
  expect(btn.getAttribute('aria-expanded')).toBe('true')
  expect(document.getElementById(btn.getAttribute('aria-controls')!)).not.toBeNull()
  expect([...row(host, 'i-tools').querySelectorAll('[data-task-id]')].map((li) => li.textContent?.replace('Move to item', ''))).toEqual([
    'Doing the parser',
    'Reviewing the parser',
    'Waiting on a key',
    'Next up',
  ])
  await click(btn)
  expect(row(host, 'i-tools').querySelector('[data-task-id]')).toBeNull()
})

test('the row button opens from the keyboard (a native button: Enter and Space click it)', async () => {
  const host = await mount()
  const btn = toggle(host, 'i-quiet')
  expect(btn.tagName).toBe('BUTTON')
  expect(btn.getAttribute('type')).toBe('button')
})

test('no items: a short empty line', async () => {
  engine.itemList.mockImplementation(async () => [])
  const host = await mount()
  expect(host.textContent).toContain('No items yet')
})

test('an engine that cannot list items shows a quiet message and does not crash', async () => {
  engine.itemList.mockImplementation(async () => {
    throw new Error('unknown method item_list')
  })
  const host = await mount()
  await settle()
  expect(host.textContent).toContain('Items could not be loaded: unknown method item_list')
})

test('the project filter goes to item_list; owners do not (an item owner is not its tasks owners)', async () => {
  await mount({ owners: ['agent:eng'] }, 'sre')
  expect(engine.itemList).toHaveBeenCalledWith({ include_closed: true, project: 'sre' })
  expect(engine.itemList.mock.calls.length).toBe(1)
  await unmount()
  engine.itemList.mockClear()
  await mount({}, '')
  expect(engine.itemList).toHaveBeenCalledWith({ include_closed: true, project: null })
})

// ---- filters inside items ---------------------------------------------------------------------------------------------

test('an owner filter narrows each item to that owner, recounts the bar, and hides items left empty', async () => {
  const host = await mount({ owners: ['agent:eng'] })
  expect(names(host)).toEqual(['Tool profiles'])
  expect(slot(row(host, 'i-tools'), 'counts')?.textContent).toBe('1 doing · 1 review · 0 blocked · 0 ready')
  expect(slot(host, 'header')?.textContent).toBe('1 item · 2 open tasks')
  // The pill stays the engine's, whatever the filtered tasks would say.
  expect(slot(row(host, 'i-tools'), 'status')?.textContent).toBe('Moving')
  await click(toggle(host, 'i-tools'))
  expect([...row(host, 'i-tools').querySelectorAll('[data-task-id]')].map((li) => (li as HTMLElement).dataset.taskId)).toEqual(['ta1', 'ta2'])
})

test('a project filter narrows the tasks of an item the same way', async () => {
  const host = await mount({ projects: ['sre'] })
  expect(names(host)).toEqual(['Tool profiles'])
  expect(slot(row(host, 'i-tools'), 'counts')?.textContent).toBe('0 doing · 1 review · 0 blocked · 0 ready')
})

test('with no filter the count line is the engine counts, whole', async () => {
  engine.itemList.mockImplementation(async () => [item({ id: 'x', name: 'Counts', status: 'moving', counts: { backlog: 0, todo: 7, doing: 2, review: 0, blocked: 0, done: 3, cancelled: 0 } }, [ta])])
  const host = await mount()
  expect(slot(row(host, 'x'), 'counts')?.textContent).toBe('2 doing · 0 review · 0 blocked · 7 ready')
})

test('a filter that matches nothing says so instead of an empty list', async () => {
  const host = await mount({ owners: ['agent:nobody'] })
  expect(rows(host).length).toBe(0)
  expect(host.textContent).toContain('No item has a task matching these filters')
})

// ---- moving a task ------------------------------------------------------------------------------------------------------

const dt = () => ({ effectAllowed: '', dropEffect: '', setData: vi.fn(), getData: () => '' })
const fire = (el: Element, type: string, extra: object = {}) =>
  act(async () => {
    const ev = new Event(type, { bubbles: true, cancelable: true })
    Object.defineProperty(ev, 'dataTransfer', { value: dt() })
    Object.assign(ev, extra)
    el.dispatchEvent(ev)
    return ev
  })

test('dropping a task row on another item row moves it once, to that item id', async () => {
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  const li = row(host, 'i-tools').querySelector('[data-task-id="ta2"]')!
  expect(li.getAttribute('draggable')).toBe('true')
  await fire(li, 'dragstart')
  await fire(row(host, 'i-quiet'), 'dragover')
  await fire(row(host, 'i-quiet'), 'drop')
  expect(engine.taskUpdate).toHaveBeenCalledTimes(1)
  expect(engine.taskUpdate).toHaveBeenCalledWith('ta2', { item: 'i-quiet' })
})

test('the target row is highlighted while a task is over it, and again plain after the drop', async () => {
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  await fire(row(host, 'i-tools').querySelector('[data-task-id="ta1"]')!, 'dragstart')
  expect(row(host, 'i-quiet').dataset.dropOver).toBeUndefined()
  const over = (await fire(row(host, 'i-quiet'), 'dragover')) as unknown as Event[]
  void over
  expect(row(host, 'i-quiet').dataset.dropOver).toBe('true')
  expect(row(host, 'i-upkeep').dataset.dropOver).toBeUndefined()
  await fire(row(host, 'i-quiet'), 'drop')
  expect(row(host, 'i-quiet').dataset.dropOver).toBeUndefined()
})

test('dragging a task over its own item neither highlights nor accepts the drop; dropping there calls nothing', async () => {
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  await fire(row(host, 'i-tools').querySelector('[data-task-id="ta1"]')!, 'dragstart')
  await fire(row(host, 'i-tools'), 'dragover')
  expect(row(host, 'i-tools').dataset.dropOver).toBeUndefined()
  await fire(row(host, 'i-tools'), 'drop')
  expect(engine.taskUpdate).not.toHaveBeenCalled()
})

test('a drop with no task in flight (a file, a link) calls nothing', async () => {
  const host = await mount()
  await fire(row(host, 'i-quiet'), 'drop')
  expect(engine.taskUpdate).not.toHaveBeenCalled()
})

test('a drag that ends elsewhere forgets the task: a later stray drop calls nothing', async () => {
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  const li = row(host, 'i-tools').querySelector('[data-task-id="ta1"]')!
  await fire(li, 'dragstart')
  await fire(li, 'dragend')
  await fire(row(host, 'i-quiet'), 'drop')
  expect(engine.taskUpdate).not.toHaveBeenCalled()
})

const menuItems = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
const key = (el: Element, k: string) => act(async () => void el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })))

test("each task's 'Move to item' menu lists the other open items, Upkeep included, and calls the same move", async () => {
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  const trigger = row(host, 'i-tools').querySelector<HTMLButtonElement>('[data-task-id="ta4"] button[title="Move to item"]')!
  await key(trigger, 'Enter')
  // Not its own item, not the done one.
  expect(menuItems().map((i) => i.textContent)).toEqual(['Quiet one', 'Upkeep · always open'])
  await act(async () => menuItems().find((i) => i.textContent?.startsWith('Upkeep'))!.click())
  expect(engine.taskUpdate).toHaveBeenCalledTimes(1)
  expect(engine.taskUpdate).toHaveBeenCalledWith('ta4', { item: 'i-upkeep' })
})

test("the engine's refusal of a move is toasted verbatim and nothing else changes", async () => {
  engine.taskUpdate.mockImplementation(async () => {
    throw new Error('item belongs to another project')
  })
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  await fire(row(host, 'i-tools').querySelector('[data-task-id="ta3"]')!, 'dragstart')
  await fire(row(host, 'i-quiet'), 'drop')
  await settle()
  expect(engine.toastError).toHaveBeenCalledWith('item belongs to another project')
})

test('a successful move refetches the items and the task lists', async () => {
  const host = await mount()
  await click(toggle(host, 'i-tools'))
  engine.itemList.mockClear()
  const invalidate = vi.spyOn(qc, 'invalidateQueries')
  await fire(row(host, 'i-tools').querySelector('[data-task-id="ta1"]')!, 'dragstart')
  await fire(row(host, 'i-quiet'), 'drop')
  await settle()
  expect(engine.itemList).toHaveBeenCalledTimes(1)
  expect(invalidate).toHaveBeenCalledWith({ queryKey: ['tasks'] })
})

// ---- live -----------------------------------------------------------------------------------------------------------------

const topic = (name: string, event: object) => {
  const e = readTopic({ topic: name, version: 1, event }, () => {
    throw new Error('malformed')
  })
  expect(e, `${name}@1 routes ${(event as { type: string }).type}`).toBeDefined()
  return act(async () => {
    dispatch([e!])
    await new Promise((r) => setTimeout(r, 400))
  })
}

test("an 'items.changed@1' event refetches item_list, once for a burst", async () => {
  await mount()
  expect(engine.itemList).toHaveBeenCalledTimes(1)
  await topic('items.changed', { type: 'ItemChanged', id: 'i-tools', project: null, kind: 'task_moved' })
  expect(engine.itemList).toHaveBeenCalledTimes(2)
  await act(async () => {
    for (const kind of ['updated', 'closed'] as const) {
      const e = readTopic({ topic: 'items.changed', version: 1, event: { type: 'ItemChanged', id: 'i-tools', project: null, kind } }, () => {
        throw new Error('malformed')
      })
      dispatch([e!])
    }
    await new Promise((r) => setTimeout(r, 400))
  })
  expect(engine.itemList).toHaveBeenCalledTimes(3)
})

test("a 'tasks.changed@1' event refetches item_list too (counts and status follow task states)", async () => {
  await mount()
  await topic('tasks.changed', { type: 'TaskChanged', id: 'ta1', project: null, kind: 'updated' })
  expect(engine.itemList).toHaveBeenCalledTimes(2)
})

test('leaving the board stops listening: an event after unmount refetches nothing', async () => {
  await mount()
  await unmount()
  unmount = async () => {}
  document.body.replaceChildren()
  engine.itemList.mockClear()
  await topic('items.changed', { type: 'ItemChanged', id: 'i-tools', project: null, kind: 'updated' })
  expect(engine.itemList).not.toHaveBeenCalled()
})

// ---- item-to-item dependencies --------------------------------------------------------------------------------------------

test("item card shows 'Waiting on <item> · N' link when depends_on is non-empty, +N for extra deps, and clicking opens that item", async () => {
  const profiles = item(
    {
      id: 'i-profiles',
      name: 'Tool profiles',
      outcome: 'Profiles ship',
      status: 'moving',
      blocks: [{ item: 'i-graphs', name: 'Task graphs', count: 6 }],
    },
    [ta],
  )
  const graphs = item(
    {
      id: 'i-graphs',
      name: 'Task graphs',
      outcome: 'Graphs ship',
      status: 'waiting',
      depends_on: [
        { item: 'i-profiles', name: 'Tool profiles', count: 6 },
        { item: 'i-limits', name: 'Usage limits', count: 2 },
        { item: 'i-queue', name: 'Stop queue', count: 1 },
      ],
    },
    [tc],
  )
  const blocked = item(
    {
      id: 'i-blocked',
      name: 'Internal blocker',
      outcome: 'Waiting on a decision',
      status: 'blocked',
    },
    [tc],
  )
  engine.itemList.mockImplementation(async () => [profiles, graphs, blocked])
  const host = await mount()

  const graphsRow = row(host, 'i-graphs')
  const link = slot(graphsRow, 'waiting-on-dep-link') as HTMLAnchorElement | null
  expect(link).not.toBeNull()
  expect(link!.tagName).toBe('A')
  expect(link!.textContent).toBe('Waiting on Tool profiles · 6')
  expect(slot(graphsRow, 'waiting-on-dep-more')?.textContent).toBe('+2')
  // An item with no depends_on does not render the waiting-on strip.
  expect(slot(row(host, 'i-profiles'), 'waiting-on-dep')).toBeNull()

  // Distinct waiting vs blocked status badges.
  const waitBadge = slot(graphsRow, 'status') as HTMLElement
  const blockedBadge = slot(row(host, 'i-blocked'), 'status') as HTMLElement
  expect(waitBadge.textContent).toBe('Waiting')
  expect(blockedBadge.textContent).toBe('Blocked')
  expect(waitBadge.dataset.status).toBe('waiting')
  expect(blockedBadge.dataset.status).toBe('blocked')
  expect(waitBadge.style.color).toBe('var(--status-warning-fg)')
  expect(blockedBadge.style.color).toBe('var(--status-danger-fg)')

  // Clicking the link opens the target item (Tool profiles) and shows its Blocks detail row.
  expect(toggle(host, 'i-profiles').getAttribute('aria-expanded')).toBe('false')
  await click(link!)
  expect(toggle(host, 'i-profiles').getAttribute('aria-expanded')).toBe('true')
  const blocksDetail = slot(row(host, 'i-profiles'), 'item-blocks')
  expect(blocksDetail?.textContent).toContain('Blocks:')
  expect(blocksDetail?.textContent).toContain('Task graphs · 6')

  // Clicking the Blocks link inside Tool profiles opens Task graphs and shows its Depends on detail row.
  const graphsLink = blocksDetail!.querySelector<HTMLAnchorElement>('a[data-dep-item="i-graphs"]')!
  await click(graphsLink)
  expect(toggle(host, 'i-graphs').getAttribute('aria-expanded')).toBe('true')
  const depsDetail = slot(row(host, 'i-graphs'), 'item-depends-on')
  expect(depsDetail?.textContent).toContain('Depends on:')
  expect(depsDetail?.textContent).toContain('Tool profiles · 6')
  expect(depsDetail?.textContent).toContain('Usage limits · 2')
})

// ---- T-858: ?item=<id|key> deep-link targeting ---------------------------------------------------------------------------

test('?item=<id> scopes to that item, marks it selected, and auto-expands it (even for done items)', async () => {
  const host = await mount({ item: 'i-tools' })
  expect(names(host)).toEqual(['Tool profiles'])
  expect(row(host, 'i-tools').dataset.selected).toBe('true')
  expect(toggle(host, 'i-tools').getAttribute('aria-expanded')).toBe('true')
  await unmount()

  // Done item auto-unfolds the Done section and expands.
  const doneHost = await mount({ item: 'i-old' })
  expect(doneHost.querySelector('[data-section="done"] button')?.getAttribute('aria-expanded')).toBe('true')
  expect(toggle(doneHost, 'i-old').getAttribute('aria-expanded')).toBe('true')
  expect(row(doneHost, 'i-old').dataset.selected).toBe('true')
})

test('?item=<missing> shows a clear item-not-found state instead of an empty filter message', async () => {
  const host = await mount({ item: '01a27758-0000-0000-0000-000000000404' })
  expect(host.querySelector('[data-slot="item-not-found"]')?.textContent).toContain('was not found')
  expect(host.textContent).not.toContain('No item has a task matching these filters')
})
