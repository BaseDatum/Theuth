// Create and edit share one dialog: it must follow the iOS keyboard band (`--visible-band`), not `90vh`, and on a phone
// the same form fills the band, keeps the title from opening the keyboard, and hides the secondary fields.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { TaskModal } from './TaskModal'

vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn() }))
vi.mock('./queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: [] }),
  useMesh: () => ({ data: undefined }),
  useTasks: () => ({ data: [] }),
  useTask: () => ({ data: undefined, isLoading: false, isError: false }),
  useInvalidateTasks: () => () => undefined,
  useBoardProjects: () => [] as string[],
}))
notifyManager.setScheduler(queueMicrotask)

const origMatchMedia = window.matchMedia
let unmount: (() => void) | null = null
afterEach(() => {
  unmount?.()
  unmount = null
  window.matchMedia = origMatchMedia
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

const create = { mode: 'create', open: true, onOpenChange: () => undefined } as const
const edit = { mode: 'edit', taskId: 't1', open: true, onOpenChange: () => undefined } as const
const dialog = () => document.querySelector<HTMLElement>('[data-slot="dialog-content"]')!
const title = () => document.querySelector<HTMLInputElement>('input[aria-label="Task title"]')!
const moreToggle = () => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === 'More options')
const buttonText = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes(text))

describe.each([
  ['create', create],
  ['edit', edit],
] as const)('%s dialog sizing', (_name, props) => {
  test.each([false, true])('follows the visible band, never 90vh (phone: %s)', async (phone) => {
    setViewport({ phone })
    await mount(props)
    // The sheet's own sizing, not dialog.tsx's base classes (which carry `--visible-band` for every dialog).
    if (phone) expect(dialog().className).toContain('h-[var(--visible-band')
    else expect(dialog().className).toContain('max-h-[calc(var(--visible-band')
    if (!phone) expect(dialog().className).not.toContain(' h-[var(--visible-band')
    expect(dialog().className).not.toContain('90vh')
  })
})

describe('create form on a phone', () => {
  test('fills the visible band as a full-screen sheet', async () => {
    setViewport({ phone: true })
    await mount(create)
    expect(dialog().className).toContain('h-[var(--visible-band,100dvh)]')
    expect(dialog().className).toContain('rounded-none')
  })

  test('does not autofocus the title, collapses More options, and keeps both create buttons', async () => {
    setViewport({ phone: true })
    await mount(create)
    expect(document.activeElement).not.toBe(title())
    const more = moreToggle()!
    expect(more).toBeDefined()
    expect(more.getAttribute('aria-expanded')).toBe('false')
    expect(document.getElementById(more.getAttribute('aria-controls')!)!.hasAttribute('hidden')).toBe(true)
    expect(buttonText('Create in backlog')).toBeDefined()
    expect(buttonText('Create & start')).toBeDefined()
    expect(document.querySelector('kbd')).toBeNull()
    await act(async () => more.click())
    expect(more.getAttribute('aria-expanded')).toBe('true')
    expect(document.getElementById(more.getAttribute('aria-controls')!)!.hasAttribute('hidden')).toBe(false)
  })
})

describe('create form on a desktop', () => {
  test('autofocuses the title, keeps the centred modal and the ⌘↵ hint, with no More options row', async () => {
    setViewport({ phone: false })
    await mount(create)
    expect(document.activeElement).toBe(title())
    expect(dialog().className).not.toContain('h-[var(--visible-band')
    expect(moreToggle()).toBeUndefined()
    expect(document.querySelector('kbd')).not.toBeNull()
  })
})
