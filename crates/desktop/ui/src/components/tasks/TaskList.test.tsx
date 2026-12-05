import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { listOrder } from './helpers'
import { TaskList } from './TaskList'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, className }: { to: string; params: { id: string }; children: unknown; className?: string }) =>
    createElement('a', { href: to.replace('$id', params.id), className }, children as never),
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
  task({ id: 'c', title: 'new todo', state: 'todo', updated_ms: 5, priority: 'urgent', parent: 'p', owner: { type: 'agent', name: 'ops' } }),
  task({ id: 'd', title: 'backlog one', state: 'backlog', updated_ms: 2 }),
  task({ id: 'e', title: 'gone', state: 'cancelled', updated_ms: 7 }),
]

let unmount = async () => {}
async function mount(tasks: Task[]) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(TaskList, { tasks, parentTitles: new Map([['p', 'Parent plan']]), mesh: undefined })))
  unmount = () => act(async () => root.unmount())
  return host
}
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

test('listOrder follows the board columns, newest update first, cancelled only on request', () => {
  expect(listOrder(TASKS, false).map((t) => t.id)).toEqual(['d', 'c', 'a', 'b'])
  expect(listOrder(TASKS, true).map((t) => t.id)).toEqual(['d', 'c', 'a', 'b', 'e'])
})

test('one link row per task, in the order given, each opening its task', async () => {
  const host = await mount(listOrder(TASKS, false))
  const rows = [...host.querySelectorAll('li')]
  expect(rows.map((r) => r.querySelector('a')?.getAttribute('href'))).toEqual(['/tasks/d', '/tasks/c', '/tasks/a', '/tasks/b'])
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
