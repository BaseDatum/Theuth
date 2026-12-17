import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterAll, afterEach, expect, test, vi } from 'vitest'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { FLAGGED_COST, FLAG_7_2, THREE_SESSION_COST, costed } from './cost.fixtures'
import { listOrder } from './helpers'
import { TaskList } from './TaskList'

// Every click the mocked Link receives: the state menu sits outside it, so a state change must never add one.
const links = vi.hoisted(() => ({ clicks: 0 }))
vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, className }: { to: string; params: { id: string }; children: unknown; className?: string }) =>
    createElement('a', { href: to.replace('$id', params.id), className, onClick: () => void links.clicks++ }, children as never),
}))

const task = (t: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 'x', title: 't', brief: '', done_when: null, attachments: [], owner: { type: 'user' }, state: 'todo', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', ...t,
  })

const TASKS = [
  task({ id: 'a', title: 'old todo', state: 'todo', updated_ms: 1 }),
  task({ id: 'b', title: 'done one', state: 'done', updated_ms: 9 }),
  task({ id: 'c', title: 'new todo', state: 'todo', updated_ms: 5, priority: 'urgent', parent: 'p', owner: { type: 'agent', name: 'ops' }, project: 'launch' }),
  task({ id: 'd', title: 'backlog one', state: 'backlog', updated_ms: 2 }),
  task({ id: 'e', title: 'gone', state: 'cancelled', updated_ms: 7 }),
]
const KIDS = new Map([['c', { done: 2, total: 5, open: 3 }]])

// jsdom has no layout: the scroller is 800 px tall, every row 32 px, like the desktop list.
const offsetHeight = Object.getOwnPropertyDescriptor(window.HTMLElement.prototype, 'offsetHeight')
// The virtualizer reads the scroller's viewport from `clientHeight` and each row from `offsetHeight`.
for (const prop of ['offsetHeight', 'clientHeight']) {
  Object.defineProperty(window.HTMLElement.prototype, prop, {
    configurable: true,
    get(this: HTMLElement) {
      return this.dataset.scroller ? 800 : 32
    },
  })
}

afterAll(() => {
  if (offsetHeight) Object.defineProperty(window.HTMLElement.prototype, 'offsetHeight', offsetHeight)
  delete (window.HTMLElement.prototype as { clientHeight?: number }).clientHeight
})

let unmount = async () => {}
async function mount(tasks: Task[], extra: Partial<Parameters<typeof TaskList>[0]> = {}) {
  const host = document.createElement('div')
  host.dataset.scroller = '1'
  // The virtualizer clamps a jump to the scroller's scrollable height.
  Object.defineProperty(host, 'scrollHeight', { configurable: true, get: () => 500 * 32 })
  // jsdom has no `scrollTo`: move the offset and say so, as a browser does.
  host.scrollTo = ((o: ScrollToOptions) => {
    host.scrollTop = o.top ?? 0
    host.dispatchEvent(new window.Event('scroll'))
  }) as typeof host.scrollTo
  document.body.append(host)
  const root = createRoot(host)
  const props = { tasks, parentTitles: new Map([['p', 'Parent plan']]), kids: KIDS, mesh: undefined, onMove: () => {}, scrollEl: host, ...extra }
  await act(async () => root.render(createElement(TaskList, props)))
  unmount = () => act(async () => root.unmount())
  return host
}
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
  links.clicks = 0
})

const row = (host: Element, id: string) => host.querySelector<HTMLElement>(`[data-task-id="${id}"]`)!
const trigger = (host: Element, id: string) => row(host, id).querySelector<HTMLButtonElement>('button[data-slot="state-trigger"]')!
const key = (el: Element, k: string) => act(async () => void el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })))
const menuItems = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]

test('listOrder: state, then priority (urgent first), then newest update; cancelled only on request', () => {
  const rows = [
    task({ id: 'todo-low-new', state: 'todo', priority: 'low', updated_ms: 90 }),
    task({ id: 'todo-high-old', state: 'todo', priority: 'high', updated_ms: 1 }),
    task({ id: 'todo-urgent-old', state: 'todo', priority: 'urgent', updated_ms: 2 }),
    task({ id: 'todo-urgent-new', state: 'todo', priority: 'urgent', updated_ms: 8 }),
    task({ id: 'todo-medium', state: 'todo', priority: 'medium', updated_ms: 50 }),
    task({ id: 'doing-low', state: 'doing', priority: 'low', updated_ms: 1 }),
    task({ id: 'backlog-low', state: 'backlog', priority: 'low', updated_ms: 1 }),
    task({ id: 'gone-urgent', state: 'cancelled', priority: 'urgent', updated_ms: 1 }),
  ]
  const want = ['backlog-low', 'todo-urgent-new', 'todo-urgent-old', 'todo-high-old', 'todo-medium', 'todo-low-new', 'doing-low']
  expect(listOrder(rows, false).map((t) => t.id)).toEqual(want)
  expect(listOrder(rows, true).map((t) => t.id)).toEqual([...want, 'gone-urgent'])
})

test('one link row per task, in the order given, each opening its task', async () => {
  const host = await mount(listOrder(TASKS, false))
  const rows = [...host.querySelectorAll('li')]
  expect(rows.map((r) => r.querySelector('a')?.getAttribute('href'))).toEqual(['/tasks/d', '/tasks/c', '/tasks/a', '/tasks/b'])
  expect(rows.every((r) => r.querySelectorAll('a').length === 1)).toBe(true)
  expect(host.querySelector('ul')?.getAttribute('aria-label')).toBe('Tasks')
  expect(rows[1]?.textContent).toContain('new todo')
  expect(rows[1]?.textContent).toContain('ops')
  expect(rows[1]?.textContent).toContain('urgent')
  expect(rows[1]?.textContent).toContain('Parent plan')
  expect(rows[0]?.querySelector('[data-slot="state"]')?.textContent).toBe('backlog')
})

test('no tasks → the empty message, no list', async () => {
  const host = await mount([])
  expect(host.querySelector('li')).toBeNull()
  expect(host.textContent).toContain('No tasks')
})

test('the state menu moves the task once with (task, state), lists the 7 states, and never opens the task', async () => {
  const onMove = vi.fn()
  const host = await mount(listOrder(TASKS, false), { onMove })
  const btn = trigger(host, 'a')
  expect(btn.getAttribute('aria-label')).toBe('Change state of old todo (now todo)')
  expect(btn.textContent).toBe('todo')
  // The trigger sits beside the row's link, not in it.
  expect(btn.closest('a')).toBeNull()
  await key(btn, 'Enter')
  expect(menuItems().map((i) => i.textContent)).toEqual(['backlog', 'todo', 'doing', 'review', 'blocked', 'done', 'cancelled'])
  const current = menuItems().find((i) => i.textContent === 'todo')!
  expect(current.getAttribute('aria-disabled')).toBe('true')
  await act(async () => menuItems().find((i) => i.textContent === 'doing')!.click())
  expect(onMove).toHaveBeenCalledTimes(1)
  expect(onMove.mock.calls[0]?.[0].id).toBe('a')
  expect(onMove.mock.calls[0]?.[1]).toBe('doing')
  expect(links.clicks).toBe(0)
  expect(document.querySelector('[role="menu"]')).toBeNull()
})

test('Escape closes the state menu without moving', async () => {
  const onMove = vi.fn()
  const host = await mount(listOrder(TASKS, false), { onMove })
  await key(trigger(host, 'a'), 'Enter')
  expect(menuItems().length).toBe(7)
  await key(document.activeElement ?? document.body, 'Escape')
  expect(document.querySelector('[role="menu"]')).toBeNull()
  expect(onMove).not.toHaveBeenCalled()
})

test('a task homed on another machine is read-only: its state trigger is disabled with the row title', async () => {
  const mesh = { self_id: 'me', self_name: 'mine', peers: [{ id: 'xeus-id', name: 'xeus', reachable: true, last_seen_ms: 0n }] } as never
  const onMove = vi.fn()
  const host = await mount([task({ id: 'm', title: 'elsewhere', home: 'xeus-id' }), task({ id: 'n', title: 'here', home: 'me' })], { mesh, onMove })
  expect(trigger(host, 'm').disabled).toBe(true)
  expect(trigger(host, 'm').title).toBe('Homed on xeus — read-only here')
  await key(trigger(host, 'm'), 'Enter')
  expect(menuItems()).toEqual([])
  expect(trigger(host, 'n').disabled).toBe(false)
})

test('project and children progress show on a row that has them, and on no other', async () => {
  const host = await mount(listOrder(TASKS, false))
  const c = row(host, 'c')
  const project = c.querySelector('[data-slot="project"]')
  const progress = c.querySelector('[data-slot="progress"]')
  expect(project?.textContent).toBe('launch')
  expect(progress?.textContent).toBe('2/5')
  expect(progress?.getAttribute('title')).toBe('2 of 5 children done · waiting on 3 of 5 children')
  for (const id of ['a', 'b', 'd']) {
    expect(row(host, id).querySelector('[data-slot="project"], [data-slot="progress"], [data-slot="narrow"]')).toBeNull()
  }
})

test('narrow width: project and progress move to a sub-row under the title, shown only below sm', async () => {
  const host = await mount(listOrder(TASKS, false))
  const sub = row(host, 'c').querySelector('[data-slot="narrow"]')!
  expect(sub.className).toContain('sm:hidden')
  expect(sub.className).toContain('flex-wrap')
  expect(sub.textContent).toContain('launch')
  expect(sub.textContent).toContain('2/5')
  // The desktop cells are the ones hidden below sm.
  for (const cell of row(host, 'c').querySelectorAll('[data-slot="project-cell"], [data-slot="progress-cell"]')) {
    expect(cell.className).toContain('hidden')
    expect(cell.className).toContain('sm:flex')
  }
  // Nothing in the row has a fixed arbitrary width that could overflow 360 px.
  expect(row(host, 'c').innerHTML).not.toMatch(/\bw-\[|min-w-\[/)
  expect(sub.innerHTML).not.toMatch(/(?:^|[\s"])(?:min-)?w-(?:\[|\d{2})/)
})

test('500 tasks render a window of rows, and scrolling brings later ones in', async () => {
  const many = Array.from({ length: 500 }, (_, i) => task({ id: `id${i}`, title: `task ${i}`, updated_ms: 1000 - i }))
  const host = await mount(many)
  const rows = () => [...host.querySelectorAll('li')]
  expect(rows().length).toBeGreaterThan(10)
  expect(rows().length).toBeLessThan(60)
  expect(row(host, 'id0')).not.toBeNull()
  expect(row(host, 'id300')).toBeNull()
  expect(rows()[0]?.getAttribute('aria-setsize')).toBe('500')
  host.scrollTop = 32 * 300
  await act(async () => void host.dispatchEvent(new window.Event('scroll')))
  expect(rows().length).toBeLessThan(60)
  expect(row(host, 'id300')).not.toBeNull()
  expect(row(host, 'id0')).toBeNull()
})

test('the returned task, outside the window, is scrolled into view and ringed', async () => {
  const many = Array.from({ length: 500 }, (_, i) => task({ id: `id${i}`, title: `task ${i}`, updated_ms: 1000 - i }))
  const host = await mount(many, { returned: 'id400' })
  await act(async () => void (await new Promise((r) => setTimeout(r, 100))))
  // The list is windowed: only a scroll to the returned row can have mounted it.
  expect(host.querySelectorAll('[data-task-id]').length).toBeLessThan(60)
  expect(row(host, 'id0')).toBeNull()
  expect(row(host, 'id400')).not.toBeNull()
  expect(row(host, 'id400').firstElementChild?.className).toContain('ring-primary')
})

test('a costed row carries the chip and the flag inside the one link, none when cost is absent', async () => {
  const host = await mount([
    costed(task({ id: 'p', title: 'three sessions' }), THREE_SESSION_COST),
    costed(task({ id: 'q', title: 'flagged' }), FLAGGED_COST, FLAG_7_2),
    costed(task({ id: 'r', title: 'no sessions' }), null),
  ])
  const [p, q, r] = [...host.querySelectorAll('li')]
  expect(p?.querySelector('a [data-slot="cost-chip"]')?.textContent).toBe('182k tok · 17 calls · 2 children')
  expect(p?.querySelector('[data-slot="cost-flag"]')).toBeNull()
  expect(q?.querySelector('a [data-slot="cost-flag"]')?.textContent).toBe('Costly 7.2x')
  expect(q?.querySelector('[data-slot="cost-flag"]')?.getAttribute('aria-label')).toContain('7.2x the median token use')
  expect(r?.querySelector('[data-slot^="cost"]')).toBeNull()
  // The cost rides next to the title, ahead of the fixed project/progress columns; a phone keeps only the flag.
  expect(p?.querySelector('[data-slot="cost-chip"]')?.className).toContain('max-sm:hidden')
  expect(q?.querySelector('[data-slot="cost-flag"]')?.className).not.toContain('max-sm:hidden')
  expect(p?.querySelector('[data-slot="cost-chip"]')?.previousElementSibling?.textContent).toBe('three sessions')
  expect(q?.querySelector('[data-slot="cost-flag"]')?.previousElementSibling?.textContent).toBe('flagged')
  // every row is still one link, beside the state menu's trigger
  expect(host.querySelectorAll('li a')).toHaveLength(3)
  expect(host.querySelectorAll('li button[data-slot="state-trigger"]')).toHaveLength(3)
})
