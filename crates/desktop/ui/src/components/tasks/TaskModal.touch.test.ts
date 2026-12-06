// The phone create/edit sheet is a scrolling column of fixed-height rows: its children must never shrink (the
// Project/State box is `overflow-hidden`, min-height 0, so it squashed to 2 px with the keyboard up), every control is a
// 44 px touch target, the accent swatches sit under their label, and the popovers a row opens are touch-height too.
// jsdom has no layout, so each clause asserts on the real class strings the components render.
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

const rows = vi.hoisted(() => ({ tasks: [] as unknown[], task: undefined as unknown }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  Link: ({ children }: { children: unknown }) => children,
}))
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
  // Radix Select/Popper in jsdom.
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
const edit = { mode: 'edit', taskId: TASKS[8]!.id, open: true, onOpenChange: () => undefined } as const

async function open(props: typeof create | typeof edit, phone = true) {
  setViewport({ phone })
  rows.tasks = TASKS
  rows.task = TASKS[8] as Task
  await mount(props)
}

const dialog = () => document.querySelector<HTMLElement>('[data-slot="dialog-content"]')!
const column = () => document.querySelector<HTMLInputElement>('input[aria-label="Task title"]')!.closest<HTMLElement>('.overflow-y-auto')!
const toggle = () => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === 'More options')!
const classes = (el: Element) => (el.getAttribute('class') ?? '').split(/\s+/).filter(Boolean)
const has = (el: Element, ...tokens: string[]) => tokens.some((t) => classes(el).includes(t))
const MODES = [
  ['create', create],
  ['edit', edit],
] as const

describe.each(MODES)('%s: the scrolling column keeps its children at natural height', (_name, props) => {
  test.each([false, true])('every direct child is shrink-0 (More options open: %s)', async (more) => {
    await open(props)
    if (more) await act(async () => toggle().click())
    const col = column()
    expect(col.children.length).toBeGreaterThan(2)
    const unprotected = [...col.children].filter((c) => !has(c, 'shrink-0') && !has(col, '[&>*]:shrink-0')).map((c) => `${c.tagName.toLowerCase()}.${c.className}`)
    expect(unprotected).toEqual([])
  })
})

describe.each(MODES)('%s: accent swatches', (_name, props) => {
  test('the label is its own block row above the swatches, which wrap and never overlap it', async () => {
    await open(props)
    await act(async () => toggle().click())
    const group = document.querySelector<HTMLElement>('[role="radiogroup"][aria-label="Accent colour"]')!
    const label = [...dialog().querySelectorAll('*')].find((e) => e.children.length === 0 && e.textContent?.trim() === 'Accent')!
    expect(label).toBeDefined()
    let lca: Element = group
    while (!lca.contains(label)) lca = lca.parentElement!
    expect(classes(lca)).toContain('flex-col')
    expect(has(group, 'flex-wrap', 'overflow-x-auto', 'grid')).toBe(true)
    for (let e: Element | null = label; e && e !== lca; e = e.parentElement) expect(has(e, 'absolute')).toBe(false)
    for (let e: Element | null = group; e && e !== lca; e = e.parentElement) expect(has(e, 'absolute')).toBe(false)
    const swatches = [...group.querySelectorAll('button')]
    expect(swatches.length).toBe(11)
    for (const s of swatches) expect(has(s, 'max-md:size-11', 'size-11', 'min-h-11')).toBe(true)
  })
})

describe.each(MODES)('%s: 44 px touch targets on a phone', (name, props) => {
  const touchClass = ['min-h-11', 'h-11', 'size-11', 'max-md:size-11', 'data-[size=sm]:h-11']
  // A control is touch-height by its own class, a form-root `[&_<tag>]:min-h-11` rule, or the 44 px row/label it fills.
  const why = (el: Element, root: Element): string | null => {
    const tag = el.tagName.toLowerCase()
    if (has(el, ...touchClass)) return 'own'
    if (has(root, `[&_${tag}]:min-h-11`)) return 'root'
    const row = el.closest('label, [class*="min-h-11"]')
    if (row && has(row, 'min-h-11')) return 'row'
    return null
  }
  const label = (el: Element) =>
    `${el.tagName.toLowerCase()}:${el.getAttribute('aria-label') ?? el.getAttribute('id') ?? (el instanceof HTMLInputElement ? el.type : null) ?? el.textContent?.trim().replace(/\s+/g, ' ').slice(0, 30) ?? ''}`

  test('lists and checks every interactive control, closed and expanded', async () => {
    await open(props)
    const root = dialog().querySelector<HTMLElement>('[class*="[&_button]:min-h-11"]')!
    expect(root, 'form root carries the phone touch selector').not.toBeNull()
    const seen: string[] = []
    const bad: string[] = []
    const scan = () => {
      for (const el of dialog().querySelectorAll('button, select, input:not([type=hidden]):not([type=file]), a[href]')) {
        const l = label(el)
        if (!seen.includes(l)) seen.push(l)
        if (!why(el, root)) bad.push(`${l} class="${el.getAttribute('class')}"`)
      }
    }
    scan()
    await act(async () => toggle().click())
    scan()
    // The named controls of the brief are among those checked: a renamed or dropped one shows here.
    expect(seen).toEqual(
      expect.arrayContaining([
        'button:More options',
        'button:Close',
        'input:Task title',
        'select:Where',
        'select:Harness',
        'button:Priority',
        'button:Dictate',
        ...(name === 'create' ? ['button:Create in backlog', 'button:Create & start', 'button:Initial state', 'button:tm-project'] : ['button:State', 'button:tme-project']),
        'button:No accent',
        'button:ochre',
      ]),
    )
    expect(bad).toEqual([])
  })
})

describe('popover rows are touch height on a phone only', () => {
  const rowsOf = (slot: string) => [...document.querySelectorAll(`[data-slot="${slot}"]`)]

  test.each([
    ['create', create, 'tm-project'],
    ['edit', edit, 'tme-project'],
  ] as const)('%s: project combobox items', async (_n, props, id) => {
    await open(props)
    await act(async () => document.getElementById(id)!.click())
    const items = rowsOf('command-item')
    expect(items.map((i) => i.textContent)).toEqual(expect.arrayContaining(['None', 'launch', 'sre']))
    for (const i of items) expect(classes(i), i.textContent ?? '').toContain('min-h-11')
  })

  test('project combobox items on a desktop keep their compact height', async () => {
    await open(create, false)
    await act(async () => document.getElementById('tm-project')!.click())
    const items = rowsOf('command-item')
    expect(items.length).toBeGreaterThan(0)
    for (const i of items) expect(classes(i)).not.toContain('min-h-11')
  })

  test('task picker items (Set parent…)', async () => {
    await open(create)
    await act(async () => toggle().click())
    await act(async () => [...document.querySelectorAll('button')].find((b) => b.textContent?.includes('Set parent'))!.click())
    const items = rowsOf('command-item')
    expect(items.length).toBeGreaterThan(0)
    for (const i of items) expect(classes(i)).toContain('min-h-11')
  })

  test('select items (State)', async () => {
    await open(create)
    const trigger = document.querySelector<HTMLElement>('[aria-label="Initial state"]')!
    await act(async () => {
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    })
    const items = rowsOf('select-item')
    expect(items.map((i) => i.textContent)).toEqual(['backlog', 'todo'])
    for (const i of items) expect(classes(i)).toContain('min-h-11')
  })

  test('select items on a desktop keep their compact height', async () => {
    await open(create, false)
    const trigger = document.querySelector<HTMLElement>('[aria-label="Initial state"]')!
    await act(async () => {
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    })
    const items = rowsOf('select-item')
    expect(items.length).toBe(2)
    for (const i of items) expect(classes(i)).not.toContain('min-h-11')
  })
})

describe('popovers clear the status bar and the search row is touch height on a phone only', () => {
  const one = (slot: string) => document.querySelector<HTMLElement>(`[data-slot="${slot}"]`)!
  const SAFE = 'env(safe-area-inset-top)'
  const openProject = async (props: typeof create | typeof edit, id: string, phone = true) => {
    await open(props, phone)
    await act(async () => document.getElementById(id)!.click())
  }

  test.each([
    ['create', create, 'tm-project'],
    ['edit', edit, 'tme-project'],
  ] as const)('%s: the project popover is capped below the safe-area top and its search row is 44 px', async (_n, props, id) => {
    await openProject(props, id)
    expect(one('popover-content').className).toContain(SAFE)
    expect(one('popover-content').className).toContain('var(--visible-band')
    expect(classes(one('command-input-wrapper'))).toContain('h-11')
    expect(classes(one('command-input-wrapper'))).not.toContain('h-9')
  })

  test('the project popover on a desktop has neither', async () => {
    await openProject(create, 'tm-project', false)
    expect(one('popover-content').className).not.toContain('safe-area-inset-top')
    expect(classes(one('command-input-wrapper'))).toContain('h-9')
    expect(classes(one('command-input-wrapper'))).not.toContain('h-11')
  })

  test('a select popover is capped below the safe-area top on a phone, not on a desktop', async () => {
    for (const phone of [true, false]) {
      await open(create, phone)
      await act(async () => {
        document.querySelector<HTMLElement>('[aria-label="Initial state"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
      })
      expect(one('select-content').className.includes('safe-area-inset-top')).toBe(phone)
      unmount?.()
      unmount = null
    }
  })
})
