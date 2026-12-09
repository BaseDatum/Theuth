// A task created from inside an item (the item graph's + Task while drilled in) is created in that item.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeAll, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { useConnection } from '@/store/connection'
import { TASKS } from './mock'
import { TaskModal } from './TaskModal'

const api = vi.hoisted(() => ({ task_update: vi.fn(), task_create: vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn(), Link: ({ children }: { children: unknown }) => children }))
vi.mock('./queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: [] }),
  useMesh: () => ({ data: undefined }),
  useTasks: () => ({ data: [], isPending: false, isError: false }),
  useInvalidateTasks: () => () => undefined,
  useBoardProjects: () => ['launch', 'sre'],
}))
notifyManager.setScheduler(queueMicrotask)

let unmount: (() => void) | null = null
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
afterEach(() => {
  unmount?.()
  unmount = null
  api.task_create.mockReset()
})

/** Open the create modal with `extra` props, type a title and press Create in backlog; returns what `task_create` got. */
async function createWith(extra: { initialItem?: string | null }) {
  api.task_create.mockImplementation(async (a: object) => ({ ...(TASKS[8] as Task), ...a, id: 'new' }))
  useConnection.setState({ api: {} as never })
  const el = document.createElement('div')
  document.body.append(el)
  const root = createRoot(el)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const props = { mode: 'create', open: true, onOpenChange: () => undefined, project: 'sre', ...extra } as const
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc, children: createElement(TaskModal, props) })))
  unmount = () => {
    act(() => root.unmount())
    el.remove()
  }
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Task title"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Ship it')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  const backlog = [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes('Create in backlog'))!
  await act(async () => backlog.click())
  expect(api.task_create).toHaveBeenCalledTimes(1)
  return api.task_create.mock.calls[0]![0] as Record<string, unknown>
}

test('create with an initial item sends that item with task_create', async () => {
  expect(await createWith({ initialItem: 'i-tools' })).toMatchObject({ title: 'Ship it', project: 'sre', item: 'i-tools' })
})

test('create with no initial item sends no item (the engine picks, or inherits the parent\'s)', async () => {
  expect(await createWith({})).not.toHaveProperty('item')
})
