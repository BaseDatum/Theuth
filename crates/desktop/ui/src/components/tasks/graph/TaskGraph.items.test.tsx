import '../../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Item } from '@/rpc/bindings/method.tasks.output'
import { counts, item, task } from './item.fixtures'

// The real TaskGraph and ItemGraph; only data, the canvas (a list of the task titles it was given), the modals and routing are faked.
const env = vi.hoisted(() => ({
  tasks: [] as Task[],
  items: [] as Item[],
  itemsStatus: 'ok' as 'ok' | 'loading' | 'error',
  supported: true,
}))

vi.mock('@tanstack/react-router', () => ({ Link: ({ children }: { children: unknown }) => createElement('a', null, children as never) }))
vi.mock('@/lib/lens', async (orig) => ({ ...(await orig<object>()), useActiveLens: () => ({ id: 'main', projects: null }) }))
vi.mock('@/components/sidebar/ProjectStyle', () => ({ ProjectIcon: () => null }))
vi.mock('../TaskModal', () => ({ TaskModal: () => null }))
vi.mock('../TaskPicker', () => ({ TaskPicker: () => null }))
vi.mock('./TaskGraphComposer', () => ({ TaskGraphComposer: () => null }))
vi.mock('./Canvas', () => ({
  default: (p: { tasks: Task[] }) => createElement('ul', { 'data-canvas': '' }, p.tasks.map((t) => createElement('li', { key: t.id }, t.title))),
}))
vi.mock('../queries', () => ({
  useTasks: () => ({ data: env.tasks, isPending: false, isLoading: false, isError: false, fetchStatus: 'idle' }),
  useItems: () => ({
    data: env.itemsStatus === 'ok' ? env.items : undefined,
    isPending: env.itemsStatus !== 'ok',
    isLoading: env.itemsStatus === 'loading',
    isError: env.itemsStatus === 'error',
    error: new Error('item_list failed: engine busy'),
    fetchStatus: env.itemsStatus === 'loading' ? 'fetching' : 'idle',
  }),
  useItemsSupported: () => env.supported,
  useBoardProjects: () => [],
  useInvalidateTasks: () => () => {},
  useLiveTasks: () => {},
}))

const { TaskGraph } = await import('./TaskGraph')

let unmount = async () => {}
let rerender = async () => {}
async function mount() {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const draw = () => act(async () => root.render(createElement(TaskGraph, { project: null, onProject: () => {}, variant: 'tile' })))
  await draw()
  await act(async () => {}) // the lazy canvas
  unmount = () => act(async () => root.unmount())
  rerender = draw
  return host
}
beforeEach(() => {
  env.itemsStatus = 'ok'
  env.supported = true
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
  await rerender()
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
