// The edit dialog (the graph's task editor) carries the same task-level Cost block as `/tasks/$id`.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import { useConnection } from '@/store/connection'
import { FLAGGED_COST, FLAG_7_2, THREE_SESSION_COST, TWO_X_COST, costed } from './cost.fixtures'
import { TaskModal } from './TaskModal'

const env = vi.hoisted(() => ({ task: undefined as unknown }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  Link: ({ children }: { children: unknown }) => createElement('a', null, children as never),
}))
vi.mock('./queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: [] }),
  useMesh: () => ({ data: undefined }),
  useTasks: () => ({ data: [] }),
  useTask: () => ({ data: env.task, isLoading: false, isError: false }),
  useInvalidateTasks: () => () => undefined,
  useBoardProjects: () => [] as string[],
}))
notifyManager.setScheduler(queueMicrotask)

const task = (t: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 't1', title: 'Review the release notes', brief: '', done_when: null, attachments: [], owner: { type: 'user' }, state: 'review', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', resolved_blockers: [], ...t,
  })

let unmount: (() => void) | null = null
afterEach(() => {
  unmount?.()
  unmount = null
})

async function mount(t: Task) {
  env.task = t
  useConnection.setState({ api: {} as never })
  const el = document.createElement('div')
  document.body.append(el)
  const root = createRoot(el)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const props = { mode: 'edit', taskId: 't1', open: true, onOpenChange: () => undefined } as const
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc, children: createElement(TaskModal, props) })))
  unmount = () => {
    act(() => root.unmount())
    el.remove()
  }
}
const block = () => document.querySelector<HTMLElement>('[data-slot="cost-block"]')
const rows = () => Object.fromEntries([...(block()?.querySelectorAll('dt') ?? [])].map((dt) => [dt.textContent, dt.nextElementSibling?.textContent]))

describe('edit dialog cost block', () => {
  test('the dialog renders the task (the existing form is intact)', async () => {
    await mount(task({}))
    expect(document.querySelector<HTMLInputElement>('input[aria-label="Task title"]')?.value).toBe('Review the release notes')
  })

  test('three sessions: the summed calls, tokens, children and sessions', async () => {
    await mount(costed(task({}), THREE_SESSION_COST))
    expect(rows()).toEqual({ 'Model calls': '17', 'Input tokens': '150,000', 'Output tokens': '32,000', Children: '2', Sessions: '3' })
    expect(block()?.querySelector('[data-slot="cost-flag-callout"]')).toBeNull()
  })

  test('a flagged task leads with the engine flag text', async () => {
    await mount(costed(task({}), FLAGGED_COST, FLAG_7_2))
    expect(block()?.querySelector('[data-slot="cost-flag-callout"]')?.textContent).toContain("7.2x the median token use of this owner's done tasks")
  })

  test('a 2x task shows no flag; no cost shows no block', async () => {
    await mount(costed(task({}), TWO_X_COST, null))
    expect(block()).not.toBeNull()
    expect(block()?.querySelector('[data-slot="cost-flag-callout"]')).toBeNull()
    unmount?.()
    await mount(task({}))
    expect(block()).toBeNull()
  })
})
