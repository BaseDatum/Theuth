import '../../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeAll, beforeEach, expect, test, vi } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Item } from '@/rpc/bindings/method.tasks.output'
import { dispatch } from '@/store/sessions'
import { counts, item, task } from './item.fixtures'

notifyManager.setScheduler(queueMicrotask)

// The real TaskGraph, ItemGraph, board item hook and TaskPicker; only the engine (`item_list`), the task list, the canvas (a
// list of the task titles it was given), the task modals and routing are faked.
const env = vi.hoisted(() => ({
  tasks: [] as Task[],
  items: [] as Item[],
  itemsStatus: 'ok' as 'ok' | 'loading' | 'error',
  supported: true,
  itemList: undefined as unknown as ReturnType<typeof vi.fn>,
  createProps: [] as { initialItem?: string | null; project?: string | null }[],
}))

vi.mock('@tanstack/react-router', () => ({ Link: ({ children }: { children: unknown }) => createElement('a', null, children as never) }))
vi.mock('@/lib/lens', async (orig) => ({ ...(await orig<object>()), useActiveLens: () => ({ id: 'main', projects: null }) }))
vi.mock('@/lib/rpc', async (orig) => ({ ...(await orig<object>()), useApi: () => ({ item_list: env.itemList }) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => env.supported, Unavailable: () => null }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>(), useProjects: () => [] }))
vi.mock('@/components/sidebar/ProjectStyle', () => ({ ProjectIcon: () => null }))
vi.mock('../TaskModal', () => ({
  TaskModal: (p: { mode: string; initialItem?: string | null; project?: string | null }) => {
    if (p.mode === 'create') env.createProps.push(p)
    return null
  },
}))
vi.mock('./TaskGraphComposer', () => ({ TaskGraphComposer: () => null }))
vi.mock('./Canvas', () => ({
  default: (p: { tasks: Task[] }) => createElement('ul', { 'data-canvas': '' }, p.tasks.map((t) => createElement('li', { key: t.id }, t.title))),
}))
vi.mock('../queries', async (orig) => ({
  ...(await orig<object>()),
  useTasks: () => ({ data: env.tasks, isPending: false, isLoading: false, isError: false, fetchStatus: 'idle' }),
  useBoardProjects: () => [],
  useInvalidateTasks: () => () => {},
  useLiveTasks: () => {},
}))

const { TaskGraph } = await import('./TaskGraph')

const { itemKeys } = await import('../items/useItems')

let unmount = async () => {}
let qc: QueryClient
const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))))
async function mount() {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc }, createElement(TaskGraph, { project: null, onProject: () => {}, variant: 'tile' }))))
  await settle() // item_list answers, then the lazy canvas
  await settle()
  unmount = () => act(async () => root.unmount())
  return host
}
/** The engine answers `item_list` with the next `env.items` and the views take it up. */
const refetchItems = async () => {
  await act(async () => void (await qc.invalidateQueries({ queryKey: itemKeys.items })))
  await settle()
}
beforeAll(() => {
  Element.prototype.hasPointerCapture ??= () => false
  Element.prototype.releasePointerCapture ??= () => undefined
  Element.prototype.scrollIntoView ??= () => undefined
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
})
beforeEach(() => {
  env.itemsStatus = 'ok'
  env.supported = true
  env.createProps = []
  env.itemList = vi.fn(async () => {
    if (env.itemsStatus === 'error') throw new Error('item_list failed: engine busy')
    if (env.itemsStatus === 'loading') return new Promise(() => {})
    return env.items
  })
  env.items = [item('i1', 'Tool profiles', { counts: counts({ doing: 1, todo: 1 }) }), item('i2', 'Voice & talk', { waitsOn: [['i1', 2]] })]
  env.tasks = [task('t1', { title: 'Profile editor', item: 'i1' }), task('t2', { title: 'Profile presets', item: 'i1' }), task('t3', { title: 'Dictation', item: 'i2' }), task('t4', { title: 'Loose bug', item: null })]
})
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

const canvas = (host: HTMLElement) => host.querySelector('[data-canvas]')
const titles = (host: HTMLElement) => [...host.querySelectorAll('[data-canvas] li')].map((l) => l.textContent)
const boxes = (host: HTMLElement) => [...host.querySelectorAll<HTMLButtonElement>('button[data-item]')].map((b) => b.dataset.item)
const button = (host: HTMLElement, name: RegExp | string) =>
  [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) => (typeof name === 'string' ? b.textContent?.trim() === name : name.test(b.textContent ?? '')))!
const press = (el: HTMLElement) => act(async () => el.click())
const escape = () => act(async () => void document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })))
const back = (host: HTMLElement) => host.querySelector<HTMLButtonElement>('button[aria-label="Back to all items"]')

test('the graph opens on the items, not on the tasks', async () => {
  const host = await mount()
  expect(boxes(host)).toEqual(['i1', 'i2'])
  expect(canvas(host)).toBeNull()
  expect(button(host, 'Items').getAttribute('aria-pressed')).toBe('true')
  expect(button(host, 'All tasks').getAttribute('aria-pressed')).toBe('false')
})

test('clicking an item opens today\'s task graph with only that item\'s tasks, and a back control returns', async () => {
  const host = await mount()
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i1"]')!)
  expect(titles(host)).toEqual(['Profile editor', 'Profile presets'])
  expect(boxes(host)).toEqual([])
  expect(host.textContent).toContain('Tool profiles')
  await press(back(host)!)
  expect(canvas(host)).toBeNull()
  expect(boxes(host)).toEqual(['i1', 'i2'])
  expect(back(host)).toBeNull()
})

test('Escape goes back from an item to the items, and does nothing on the items', async () => {
  const host = await mount()
  await escape()
  expect(boxes(host)).toEqual(['i1', 'i2'])
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i2"]')!)
  expect(titles(host)).toEqual(['Dictation'])
  await escape()
  expect(canvas(host)).toBeNull()
  expect(boxes(host)).toEqual(['i1', 'i2'])
})

test('Escape that a dialog already took does not also leave the item', async () => {
  const host = await mount()
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i1"]')!)
  document.body.addEventListener('keydown', (e) => e.preventDefault(), { once: true })
  await escape()
  expect(titles(host)).toEqual(['Profile editor', 'Profile presets'])
})

test('the toggle switches to the full task graph (every task, items or not) and back to the items', async () => {
  const host = await mount()
  await press(button(host, 'All tasks'))
  expect(titles(host)).toEqual(['Profile editor', 'Profile presets', 'Dictation', 'Loose bug'])
  expect(boxes(host)).toEqual([])
  expect(button(host, 'All tasks').getAttribute('aria-pressed')).toBe('true')
  await press(button(host, 'Items'))
  expect(boxes(host)).toEqual(['i1', 'i2'])
  expect(canvas(host)).toBeNull()
})

test('the Items toggle from inside an item also returns to the items', async () => {
  const host = await mount()
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i1"]')!)
  await press(button(host, 'Items'))
  expect(boxes(host)).toEqual(['i1', 'i2'])
})

test('an item that is no longer open (closed while drilled in) drops back to the items', async () => {
  const host = await mount()
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i2"]')!)
  expect(titles(host)).toEqual(['Dictation'])
  env.items = [env.items[0]!]
  await refetchItems()
  expect(boxes(host)).toEqual(['i1'])
  expect(canvas(host)).toBeNull()
})

test('an engine without items opens on the tasks and offers no items toggle', async () => {
  env.supported = false
  const host = await mount()
  expect(titles(host)).toHaveLength(4)
  expect(button(host, 'Items')).toBeUndefined()
})

test('loading, error and empty are plain', async () => {
  env.itemsStatus = 'loading'
  let host = await mount()
  expect(host.querySelector('[data-slot="skeleton"]')).not.toBeNull()
  expect(boxes(host)).toEqual([])
  await unmount()
  env.itemsStatus = 'error'
  host = await mount()
  expect(host.textContent).toContain('item_list failed: engine busy')
  await unmount()
  env.itemsStatus = 'ok'
  env.items = []
  host = await mount()
  expect(host.textContent).toContain('No items yet')
})

test('the graph lists the open items of its project through item_list', async () => {
  await mount()
  expect(env.itemList).toHaveBeenCalledWith({ include_closed: false, project: null })
})

test("an items.changed event refetches the graph's items", async () => {
  const host = await mount()
  expect(boxes(host)).toEqual(['i1', 'i2'])
  env.items = [...env.items, item('i3', 'Routines')]
  dispatch([{ key: 'items.changed@1', event: { type: 'ItemChanged', id: 'i3', kind: 'created', project: 'p' } }] as never)
  await act(async () => void (await new Promise((r) => setTimeout(r, 400)))) // the live debounce
  await settle()
  expect(boxes(host)).toEqual(['i1', 'i2', 'i3'])
})

const picked = () => [...document.querySelectorAll('[cmdk-item] > span:first-child')].map((s) => s.textContent)
const openUnder = async (host: HTMLElement) => {
  await press(button(host, /Under/))
  await settle()
}

test("while drilled in, the Under picker lists only that item's tasks", async () => {
  const host = await mount()
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i1"]')!)
  await openUnder(host)
  expect(picked()).toEqual(['Profile editor', 'Profile presets'])
})

test('on All tasks the Under picker lists every task', async () => {
  const host = await mount()
  await press(button(host, 'All tasks'))
  await openUnder(host)
  expect(picked()).toEqual(['Profile editor', 'Profile presets', 'Dictation', 'Loose bug'])
})

test('+ Task while drilled in pre-assigns the item (and its project)', async () => {
  const host = await mount()
  await press(host.querySelector<HTMLButtonElement>('button[data-item="i1"]')!)
  await press(button(host, 'Task'))
  expect(env.createProps.at(-1)).toMatchObject({ initialItem: 'i1', project: 'p' })
})

test('+ Task on All tasks assigns no item', async () => {
  const host = await mount()
  await press(button(host, 'All tasks'))
  await press(button(host, 'Task'))
  expect(env.createProps.at(-1)?.initialItem ?? null).toBeNull()
})
