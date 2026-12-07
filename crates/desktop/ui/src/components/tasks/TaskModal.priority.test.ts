// Owner bug (iPhone, 2026-12-07): "I don't even see priority on the task as a thing I can set on mobile". On a phone the
// Priority row sat inside the collapsed "More options"; it now sits beside State, always visible, and saves like before.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeAll, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { useConnection } from '@/store/connection'
import { TASKS } from './mock'
import { TaskModal } from './TaskModal'

const api = vi.hoisted(() => ({ task_update: vi.fn(), task_create: vi.fn() }))
const rows = vi.hoisted(() => ({ tasks: [] as unknown[], task: undefined as unknown }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn(), Link: ({ children }: { children: unknown }) => children }))
vi.mock('./queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: [] }),
  useMesh: () => ({ data: undefined }),
  useTasks: () => ({ data: rows.tasks, isPending: false, isError: false }),
  useTask: () => ({ data: rows.task, isLoading: false, isError: false }),
  useInvalidateTasks: () => () => undefined,
  useBoardProjects: () => ['launch', 'sre'],
}))
notifyManager.setScheduler(queueMicrotask)

const origMatchMedia = window.matchMedia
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
  window.matchMedia = origMatchMedia
  rows.tasks = []
  rows.task = undefined
  api.task_update.mockReset()
  api.task_create.mockReset()
})

function setViewport({ phone }: { phone: boolean }) {
  window.matchMedia = ((query: string) => ({
    matches: phone && (query.includes('max-width: 767px') || query.includes('pointer: coarse')),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
}

async function mount(props: Parameters<typeof TaskModal>[0]) {
  useConnection.setState({ api: {} as never })
  const el = document.createElement('div')
  document.body.append(el)
  const root = createRoot(el)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc, children: createElement(TaskModal, props) })))
  unmount = () => {
    act(() => root.unmount())
    el.remove()
  }
}

const SOURCE = TASKS[8] as Task
const create = { mode: 'create', open: true, onOpenChange: () => undefined } as const
const edit = { mode: 'edit', taskId: SOURCE.id, open: true, onOpenChange: () => undefined } as const

async function open(props: typeof create | typeof edit, phone = true) {
  setViewport({ phone })
  rows.tasks = TASKS
  rows.task = { ...SOURCE, priority: 'medium' }
  await mount(props)
}

const trigger = () => document.querySelector<HTMLElement>('button[aria-label="Priority"]')
/** Whether `el` or an ancestor is hidden: the `hidden` attribute, or a `hidden` / zero-height class. */
const hiddenAbove = (el: Element) => {
  for (let e: Element | null = el; e; e = e.parentElement) if (e.hasAttribute('hidden') || /(^|\s)(hidden|h-0|max-h-0|invisible)(\s|$)/.test(e.getAttribute('class') ?? '')) return true
  return false
}
const moreToggle = () => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === 'More options')!
const rowLabels = (el: Element) => [...(el.closest('.divide-y')?.children ?? [])].map((r) => r.textContent)

describe.each([
  ['create', create],
  ['edit', edit],
] as const)('%s on a phone: Priority is always visible', (_name, props) => {
  test('the Priority select renders without opening More options, beside State, outside the collapsed block', async () => {
    await open(props)
    const more = moreToggle()
    expect(more.getAttribute('aria-expanded')).toBe('false')
    const p = trigger()
    expect(p, 'Priority select').not.toBeNull()
    expect(hiddenAbove(p!)).toBe(false)
    expect(document.getElementById(more.getAttribute('aria-controls')!)!.contains(p)).toBe(false)
    expect(rowLabels(p!).map((t) => t?.replace(/\s+/g, ''))).toEqual(expect.arrayContaining([expect.stringMatching(/^State/), expect.stringMatching(/^Priority/)]))
    expect(p!.className).toContain('h-11') // the ROW_TRIGGER of every phone row, its tap area stretched over the 44 px row
    expect(p!.closest('div.relative')!.className).toContain('min-h-11')
    // not duplicated once More options is open
    await act(async () => more.click())
    expect(document.querySelectorAll('button[aria-label="Priority"]')).toHaveLength(1)
  })
})

describe('on a desktop Priority stays in the property strip', () => {
  test.each([create, edit])('mode %#', async (props) => {
    await open(props, false)
    expect(trigger()).not.toBeNull()
    expect(hiddenAbove(trigger()!)).toBe(false)
  })
})

const pick = async (value: string) => {
  await act(async () => void trigger()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))
  const item = [...document.querySelectorAll<HTMLElement>('[data-slot="select-item"]')].find((i) => i.textContent === value)!
  expect(item, `option ${value}`).toBeDefined()
  await act(async () => void item.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })))
}

describe('Priority saves from the phone view', () => {
  test('detail: picking a priority calls the update with { priority } and the row reads it back', async () => {
    api.task_update.mockImplementation(async (_id: string, patch: object) => ({ ...SOURCE, ...patch }))
    await open(edit)
    expect(trigger()!.textContent).toBe('medium')
    await pick('urgent')
    expect(api.task_update).toHaveBeenCalledTimes(1)
    expect(api.task_update).toHaveBeenCalledWith(SOURCE.id, { priority: 'urgent' })
    // the answer lands in the task cache; the modal reads the task from the (mocked) query, so feed it the same record
    rows.task = { ...SOURCE, priority: 'urgent' }
    unmount?.()
    await mount(edit)
    expect(trigger()!.textContent).toBe('urgent')
  })

  test('create: the chosen priority goes into task_create', async () => {
    api.task_create.mockImplementation(async (a: object) => ({ ...SOURCE, ...a, id: 'new' }))
    await open(create)
    await pick('high')
    expect(trigger()!.textContent).toBe('high')
    const input = document.querySelector<HTMLInputElement>('input[aria-label="Task title"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Ship it')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    const backlog = [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes('Create in backlog'))!
    await act(async () => backlog.click())
    expect(api.task_create).toHaveBeenCalledTimes(1)
    expect(api.task_create.mock.calls[0]![0]).toMatchObject({ title: 'Ship it', priority: 'high', state: 'backlog' })
  })
})
