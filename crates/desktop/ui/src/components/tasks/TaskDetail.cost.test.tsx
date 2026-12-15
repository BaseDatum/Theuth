// The task-level cost rollup on `/tasks/$id`: what the three sessions added up to, and the engine's flag. Heavy children
// (the thread document, hierarchy, pickers) are stubbed; the existing per-session `Cost` section is not under test.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import { FLAGGED_COST, FLAG_5_2_CALLS, FLAG_7_2, HUGE_COST, THREE_SESSION_COST, TWO_X_COST, costed } from './cost.fixtures'

const env = vi.hoisted(() => ({ task: undefined as unknown }))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children: unknown }) => createElement('a', null, children as never),
  useNavigate: () => () => {},
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => false, useSupported: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('streamdown', () => ({ defaultRehypePlugins: {}, Streamdown: ({ children }: { children: unknown }) => createElement('div', null, children as never) }))
vi.mock('@/components/chat/ProjectPicker', () => ({ ProjectPicker: () => null }))
vi.mock('@/components/sidebar/ProjectStyle', () => ({ ProjectIcon: () => null }))
vi.mock('@/components/editor/DocumentPage', () => ({
  Frame: ({ title, children }: { title: unknown; children: unknown }) => createElement('div', null, title as never, children as never),
  Live: () => null,
}))
vi.mock('@/components/editor/useDocument', () => ({ useDocument: () => ({}) }))
vi.mock('./Attachments', () => ({ AttachmentsEditor: () => null }))
vi.mock('./HierarchyFields', () => ({ AccentField: () => null, ChildrenList: () => null, ParentBreadcrumb: () => null, ParentField: () => null }))
vi.mock('./MoveHome', () => ({ MoveButton: () => null, TaskMenu: () => null }))
vi.mock('./OwnerSelect', () => ({ OwnerSelect: () => null }))
vi.mock('./TaskChips', () => ({ TaskChips: () => null }))
vi.mock('./TaskModal', () => ({ blockersOf: () => new Set<string>(), dependentsOf: () => new Set<string>() }))
vi.mock('./queries', () => {
  const idle = { data: undefined, isPending: false, isError: false }
  const mut = { mutate: () => {}, isPending: false }
  return {
    useTask: () => ({ ...idle, data: env.task }),
    useTaskEvents: () => ({ ...idle, data: [] }),
    useMesh: () => idle,
    useTasks: () => ({ ...idle, data: [] }),
    useAgents: () => ({ ...idle, data: [] }),
    useTaskUpdate: () => mut,
    useMoveTask: () => mut,
    useCloseDone: () => mut,
    useInvalidateTasks: () => () => {},
    doneBecause: () => ({ type: 'intent_met' }),
  }
})

const { TaskDetail } = await import('./TaskDetail')

const task = (t: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 'x', title: 'Review the release notes', brief: '', done_when: null, attachments: [], owner: { type: 'agent', name: 'ops' }, state: 'review', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', resolved_blockers: [], ...t,
  })

let unmount = async () => {}
async function mount(t: Task): Promise<HTMLElement> {
  env.task = t
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc, children: createElement(TaskDetail, { id: t.id }) })))
  unmount = () => act(async () => root.unmount())
  return host
}
beforeEach(() => localStorage.clear())
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

const block = (host: HTMLElement) => host.querySelector<HTMLElement>('[data-slot="cost-block"]')
/** The block as label → value, from its definition list. */
const rows = (host: HTMLElement) => {
  const dl = block(host)?.querySelector('dl')
  const out: Record<string, string> = {}
  dl?.querySelectorAll('dt').forEach((dt) => {
    out[dt.textContent ?? ''] = dt.nextElementSibling?.textContent ?? ''
  })
  return out
}

describe('TaskDetail cost block', () => {
  test('the task renders (the existing page is intact)', async () => {
    const host = await mount(task({}))
    expect(host.textContent).toContain('Review the release notes')
    expect(host.textContent).toContain('Sessions')
  })

  test('three sessions: calls 5+9+3, input 150,000, output 32,000, two children, three sessions', async () => {
    const host = await mount(costed(task({}), THREE_SESSION_COST))
    expect(rows(host)).toEqual({ 'Model calls': '17', 'Input tokens': '150,000', 'Output tokens': '32,000', Children: '2', Sessions: '3' })
    expect(block(host)?.querySelector('[data-slot="cost-flag-callout"]')).toBeNull()
  })

  test('the flag leads the block as an alert line with the ratio, basis and median', async () => {
    const host = await mount(costed(task({}), FLAGGED_COST, FLAG_7_2))
    const callout = block(host)?.querySelector<HTMLElement>('[data-slot="cost-flag-callout"]')
    expect(callout?.getAttribute('role')).toBe('alert')
    expect(callout?.textContent).toContain("7.2x the median token use of this owner's done tasks (median 75k tokens)")
    expect(callout?.querySelector('svg')).not.toBeNull()
    // first child of the block (after the heading): the flag comes before the numbers
    expect(block(host)?.firstElementChild?.tagName).toBe('H3')
    expect(block(host)?.children[1]).toBe(callout)
    expect(rows(host)['Model calls']).toBe('31')
  })

  test('a call-basis flag names calls', async () => {
    const host = await mount(costed(task({}), FLAGGED_COST, FLAG_5_2_CALLS))
    expect(block(host)?.textContent).toContain("5.2x the median model calls of this owner's done tasks")
  })

  test('a 2x task has its cost and no flag', async () => {
    const host = await mount(costed(task({}), TWO_X_COST, null))
    expect(rows(host)['Model calls']).toBe('12')
    expect(rows(host).Children).toBe('0')
    expect(block(host)?.querySelector('[data-slot="cost-flag-callout"]')).toBeNull()
  })

  test('the UI never recomputes the flag: a huge cost with no cost_flag has no callout', async () => {
    const host = await mount(costed(task({}), HUGE_COST))
    expect(rows(host)['Model calls']).toBe('4,000')
    expect(host.textContent).not.toMatch(/the median/)
    expect(block(host)?.querySelector('[data-slot="cost-flag-callout"]')).toBeNull()
  })

  test.each([[null], [undefined]])('cost %s: no block, no heading, nothing else moves', async (cost) => {
    const host = await mount(cost === null ? costed(task({}), null) : task({}))
    expect(block(host)).toBeNull()
    expect(host.textContent).not.toContain('Model calls')
    expect(host.textContent).toContain('Sessions')
  })
})
