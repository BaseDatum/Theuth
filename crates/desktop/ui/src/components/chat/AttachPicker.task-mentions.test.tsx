import '../settings/test-dom'
if (!Element.prototype.scrollIntoView) Element.prototype.scrollIntoView = () => {}
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, createRef } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { AttachRef } from '@/lib/attach'
import { rankTaskMentions, replaceAtWithText } from '@/lib/task-keys'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Item } from '@/rpc/bindings/method.tasks.output'
import { receiveComponent } from '@/rpc/bindings/receive'

const mocks = vi.hoisted(() => ({
  tasksList: vi.fn(),
  itemList: vi.fn(),
  notes: [] as DocSummary[],
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({
    tasks_list: mocks.tasksList,
    item_list: mocks.itemList,
    search: vi.fn(async () => ({ groups: [] })),
    list_sessions: vi.fn(async () => []),
    knowledge_list: vi.fn(async () => []),
    list_artifacts: vi.fn(async () => []),
    meeting_list: vi.fn(async () => []),
  }),
}))
vi.mock('@/rpc/capabilities', () => ({
  useQuerySupport: (methods: string[]) => methods.includes('tasks_list') || methods.includes('item_list'),
}))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: undefined }) }))
vi.mock('@/components/notes/useNotes', () => ({ useNotes: () => ({ data: mocks.notes }) }))

import { AttachPicker } from './AttachPicker'

const mkTask = (over: Partial<Task> & Pick<Task, 'id' | 'key' | 'title'>): Task =>
  receiveComponent('method.roster.output.Task', {
    brief: '',
    external: [],
    done_when: null,
    attachments: [],
    owner: { type: 'user' },
    state: 'doing',
    reviewer: null,
    blockers: [],
    blocks: [],
    parent: null,
    project: 'Theuth',
    where: null,
    home: null,
    harness: null,
    thread: null,
    checkout: null,
    schedule: null,
    created_by: 'user',
    created_ms: 1000,
    updated_ms: 2000,
    no_progress_count: 0,
    next_wake_after_ms: null,
    priority: 'medium',
    resolved_blockers: [],
    item: null,
    ...over,
  })

const mkItem = (over: Partial<Item> & Pick<Item, 'id' | 'key' | 'name'>): Item => ({
  outcome: 'Ship it',
  owner: { type: 'user' },
  project: 'Theuth',
  status: 'moving',
  is_upkeep: false,
  closed_ms: null,
  created_ms: 1500,
  counts: { backlog: 0, todo: 1, doing: 1, review: 0, blocked: 0, done: 0, cancelled: 0 },
  cross_item_edges: [],
  depends_on: [],
  blocks: [],
  events: [],
  tasks: [],
  waiting_on_you: [],
  ...over,
})

const TASKS: Task[] = [
  mkTask({ id: 't-412', key: 'T-412', title: 'Ship login token refresh', updated_ms: 5000 }),
  mkTask({ id: 't-41', key: 'T-41', title: 'Polish board filters', updated_ms: 4000 }),
  mkTask({ id: 't-99', key: 'T-99', title: 'Fix login redirect loop', updated_ms: 3000 }),
]

const ITEMS: Item[] = [
  mkItem({ id: 'i-4', key: 'T-4', name: 'Authentication & login overhaul', created_ms: 4500 }),
  mkItem({ id: 'i-7', key: 'T-7', name: 'Human-readable task keys', created_ms: 2500 }),
]

let unmount = async () => {}

async function mountPicker({
  at = '',
  onAttach = vi.fn(),
  onMentionKey = vi.fn(),
  onClose = vi.fn(),
}: {
  at?: string
  onAttach?: (refs: AttachRef[]) => void
  onMentionKey?: (key: string) => void
  onClose?: () => void
} = {}) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const render = async (word: string) => {
    await act(async () => {
      root.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(AttachPicker, {
            session: null,
            open: true,
            at: word,
            anchor: createRef<HTMLElement>(),
            onClose,
            onAttach,
            onMentionKey,
          }),
        ),
      )
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 15))
    })
  }
  await render(at)
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  return { render, onAttach, onMentionKey, onClose }
}

beforeEach(() => {
  vi.clearAllMocks()
  mocks.tasksList.mockResolvedValue(TASKS)
  mocks.itemList.mockResolvedValue(ITEMS)
  mocks.notes = [
    { id: 'note-1', title: 'Release notes', project: 'Theuth', updated_ms: 6000, kind: 'note' } as unknown as DocSummary,
  ]
})

afterEach(async () => {
  await unmount()
})

describe('composer @-mention for tasks and items', () => {
  test('rankTaskMentions ranks exact key → key prefix → title match across tasks and items', () => {
    const byKey = rankTaskMentions(TASKS, ITEMS, 'T-4')
    expect(byKey.map((e) => e.key)).toEqual(['T-4', 'T-41', 'T-412'])

    const byTitle = rankTaskMentions(TASKS, ITEMS, 'login')
    expect(byTitle.map((e) => e.key)).toEqual(['T-412', 'T-4', 'T-99'])
  })

  test('replaceAtWithText inserts the key with a trailing space and returns updated caret', () => {
    expect(replaceAtWithText('Check @T-4', 6, 'T-4', 'T-412')).toEqual({
      text: 'Check T-412 ',
      caret: 12,
    })
    expect(replaceAtWithText('Look at @login please', 8, 'login', 'T-99')).toEqual({
      text: 'Look at T-99 please',
      caret: 13,
    })
  })

  test('typing @ offers tasks and items alongside existing note entries without breaking attach', async () => {
    const onAttach = vi.fn()
    const onMentionKey = vi.fn()
    await mountPicker({ at: '', onAttach, onMentionKey })

    const keys = [...document.body.querySelectorAll<HTMLElement>('[data-mention-key]')].map((el) => el.dataset.mentionKey)
    expect(keys).toContain('T-412')
    expect(keys).toContain('T-4')
    expect(keys).toContain('T-7')
    // Existing note entry stays in the popover and still calls onAttach when picked.
    const noteRow = [...document.body.querySelectorAll<HTMLElement>('[cmdk-item]')].find((el) =>
      el.textContent?.includes('Release notes'),
    )
    expect(noteRow).toBeTruthy()
    await act(async () => noteRow!.click())
    expect(onAttach).toHaveBeenCalledTimes(1)
    expect(onMentionKey).not.toHaveBeenCalled()
  })

  test('typing @T-4 and @login filters tasks and items live; clicking inserts key', async () => {
    const onMentionKey = vi.fn()
    const onAttach = vi.fn()
    const { render } = await mountPicker({ at: 'T-4', onAttach, onMentionKey })

    const keyRows = [...document.body.querySelectorAll<HTMLElement>('[data-mention-key]')].map((el) => el.dataset.mentionKey)
    expect(keyRows).toEqual(['T-4', 'T-41', 'T-412'])

    await render('login')
    const titleRows = [...document.body.querySelectorAll<HTMLElement>('[data-mention-key]')].map((el) => el.dataset.mentionKey)
    expect(titleRows).toEqual(['T-412', 'T-4', 'T-99'])

    const pickItem = document.body.querySelector<HTMLElement>('[data-mention-key="T-4"]')!
    await act(async () => pickItem.click())
    expect(onMentionKey).toHaveBeenCalledWith('T-4')
    expect(onAttach).not.toHaveBeenCalled()
  })

  test('keyboard ArrowDown / ArrowUp / Enter / Escape work in the composer @ picker', async () => {
    const onMentionKey = vi.fn()
    const onClose = vi.fn()
    await mountPicker({ at: 'T-4', onMentionKey, onClose })

    // Initial highlight is T-4; ArrowDown moves to T-41, ArrowDown to T-412, ArrowUp back to T-41, Enter inserts T-41.
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }))
    })
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }))
    })
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }))
    })
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
    })
    expect(onMentionKey).toHaveBeenCalledWith('T-41')

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    })
    expect(onClose).toHaveBeenCalledTimes(1)
  })
})
