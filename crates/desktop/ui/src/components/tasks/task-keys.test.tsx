import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Schema } from 'prosemirror-model'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { collectCitations, parseTheuthHref, routeOf } from '@/lib/citations'
import { extractCandidateTaskKeys, linkifyTaskKeysMarkdown, splitTextWithTaskKeys } from '@/lib/task-keys'
import { buildTaskKeyDecorations, collectDocCandidateKeys } from '@/components/editor/taskKeyLinks'
import type { Project } from '@/rpc/bindings/method.agent.output'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Item, ResolvedKey } from '@/rpc/bindings/method.tasks.output'
import { receiveComponent } from '@/rpc/bindings/receive'

const env = vi.hoisted(() => ({
  task: undefined as Task | undefined,
  taskError: null as Error | null,
  taskGetIds: [] as string[],
  itemGet: vi.fn(),
  navigate: vi.fn(),
  projectUpdate: vi.fn(),
  querySupport: false,
}))

vi.mock('@tanstack/react-router', () => ({
  Link: ({
    to,
    params,
    search,
    children,
    ...rest
  }: {
    to: string
    params?: { id?: string }
    search?: Record<string, unknown>
    children?: ReactNode
    [k: string]: unknown
  }) => {
    const base = params?.id ? to.replace('$id', params.id) : to
    const qs = search && Object.keys(search).length > 0 ? `?${new URLSearchParams(Object.entries(search).map(([k, v]) => [k, String(v)])).toString()}` : ''
    return createElement('a', { ...rest, href: `${base}${qs}` }, children)
  },
  useNavigate: () => env.navigate,
  getRouteApi: () => ({ useSearch: () => ({}), useNavigate: () => env.navigate }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => env.querySupport, useSupported: () => false }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({
    project_update: (...args: unknown[]) => env.projectUpdate(...args),
    item_get: (...args: unknown[]) => env.itemGet(...args),
  }),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('streamdown', () => ({ defaultRehypePlugins: {}, Streamdown: ({ children }: { children?: ReactNode }) => createElement('div', null, children) }))
vi.mock('@/components/chat/ProjectPicker', () => ({ ProjectPicker: () => null }))
vi.mock('@/components/sidebar/ProjectStyle', () => ({ ProjectIcon: () => null }))
vi.mock('@/components/editor/DocumentPage', () => ({
  Frame: ({ title, children }: { title?: ReactNode; children?: ReactNode }) => createElement('div', null, title, children),
  Live: () => null,
}))
vi.mock('@/components/editor/useDocument', () => ({ useDocument: () => ({}) }))
vi.mock('./Attachments', () => ({ AttachmentCount: () => null, AttachmentsEditor: () => null }))
vi.mock('./HierarchyFields', () => ({ AccentField: () => null, ChildrenList: () => null, ParentBreadcrumb: () => null, ParentField: () => null }))
vi.mock('./MoveHome', () => ({ CardMenu: () => null, MoveButton: () => null, TaskMenu: () => null }))
vi.mock('./OwnerSelect', () => ({ OwnerSelect: () => null }))
vi.mock('./TaskChips', () => ({ TaskChips: () => null }))
vi.mock('./TaskModal', () => ({ blockersOf: () => new Set<string>(), dependentsOf: () => new Set<string>() }))
vi.mock('./queries', () => {
  const idle = { data: undefined, isPending: false, isError: false }
  const mut = { mutate: () => {}, isPending: false }
  return {
    useTask: (id: string) => {
      env.taskGetIds.push(id)
      if (env.taskError) return { ...idle, isError: true, error: env.taskError }
      return { ...idle, data: env.task }
    },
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

const { TaskCard } = await import('./Board')
const { TaskDetail } = await import('./TaskDetail')
const { ItemGraph } = await import('./graph/ItemGraph')
const { WakeCard } = await import('@/components/chat/HarnessCards')
const { TaskKeyText } = await import('@/components/chat/TaskKeyText')
const { ProjectKeyField } = await import('@/components/projects/ProjectDetail')

const SAMPLE_UUID = '019a2071-0000-7000-8000-000000000412'

const sampleTask = (over: Partial<Task> = {}): Task =>
  receiveComponent('method.roster.output.Task', {
    id: SAMPLE_UUID,
    key: 'T-412',
    title: 'Ship human-readable task keys',
    brief: 'Tracks T-412 rollout',
    done_when: null,
    attachments: [],
    owner: { type: 'agent', name: 'builder' },
    state: 'doing',
    reviewer: null,
    blockers: [],
    blocks: [],
    parent: null,
    project: 'Theuth',
    where: null,
    home: null,
    harness: null,
    external: [],
    thread: null,
    checkout: null,
    schedule: null,
    created_by: 'user',
    created_ms: 0,
    updated_ms: 0,
    no_progress_count: 0,
    next_wake_after_ms: null,
    priority: 'high',
    resolved_blockers: [],
    item: null,
    ...over,
  })

const sampleItem = (over: Partial<Item> = {}): Item => ({
  id: '019a2071-0000-7000-8000-000000000007',
  key: 'T-7',
  name: 'Human-readable keys',
  outcome: 'Every task and item has a short project key',
  owner: { type: 'user' },
  project: 'Theuth',
  status: 'moving',
  is_upkeep: false,
  closed_ms: null,
  created_ms: 0,
  counts: { backlog: 0, todo: 1, doing: 1, review: 0, blocked: 0, done: 2, cancelled: 0 },
  cross_item_edges: [],
  depends_on: [],
  blocks: [],
  events: [],
  tasks: [],
  waiting_on_you: [],
  ...over,
})

const unmounts: (() => Promise<void>)[] = []
async function mount(node: ReactNode): Promise<HTMLElement> {
  const host = document.createElement('div')
  document.body.append(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const root = createRoot(host)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc }, node))
  })
  unmounts.push(async () => {
    await act(async () => root.unmount())
    host.remove()
  })
  return host
}

afterEach(async () => {
  for (const u of unmounts.splice(0)) await u()
  env.task = undefined
  env.taskError = null
  env.taskGetIds.length = 0
  env.itemGet.mockReset()
  env.navigate.mockReset()
  env.projectUpdate.mockReset()
  env.querySupport = false
})

describe('key display across surfaces', () => {
  test('board TaskCard renders T-412 in data-slot="task-key"', async () => {
    const t = sampleTask()
    const host = await mount(createElement('ul', null, createElement(TaskCard, { task: t })))
    expect(host.querySelector('[data-slot="task-key"]')?.textContent).toBe('T-412')
  })

  test('TaskDetail displays copyable T-412, copies on click, and resolves both key and UUID routes', async () => {
    const writeText = vi.fn(async () => {})
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
    env.task = sampleTask()

    const hostByKey = await mount(createElement(TaskDetail, { id: 'T-412' }))
    expect(env.taskGetIds).toContain('T-412')
    const keyBtn = hostByKey.querySelector<HTMLButtonElement>('button[data-slot="task-key"]')
    expect(keyBtn?.textContent).toBe('T-412')
    await act(async () => keyBtn?.click())
    expect(writeText).toHaveBeenCalledWith('T-412')

    const hostByUuid = await mount(createElement(TaskDetail, { id: SAMPLE_UUID }))
    expect(env.taskGetIds).toContain(SAMPLE_UUID)
    expect(hostByUuid.querySelector('[data-slot="task-key"]')?.textContent).toBe('T-412')
  })

  test('TaskDetail redirects /tasks/T-7 to the item view when T-7 is an item', async () => {
    env.taskError = new Error('T-7 is an item ("Human-readable keys"), not a task; use an item tool instead')
    env.querySupport = true
    env.itemGet.mockResolvedValueOnce(sampleItem())

    await mount(createElement(TaskDetail, { id: 'T-7' }))
    await vi.waitFor(() => {
      expect(env.itemGet).toHaveBeenCalledWith('T-7')
      expect(env.navigate).toHaveBeenCalledWith({
        to: '/tasks',
        search: { view: 'items', item: 'T-7', project: 'Theuth' },
        replace: true,
      })
    })
  })

  test('ItemGraph renders item key T-7', async () => {
    const host = await mount(createElement(ItemGraph, { items: [sampleItem()], onOpen: () => {} }))
    expect(host.querySelector('[data-slot="item-key"]')?.textContent).toBe('T-7')
  })

  test('chat WakeCard shows task key T-412 and links to /tasks/T-412', async () => {
    const host = await mount(
      createElement(WakeCard, {
        id: 'wake-1',
        kind: 'wake',
        task: SAMPLE_UUID,
        taskKey: 'T-412',
        title: 'Ship human-readable task keys',
        reason: 'assigned',
      }),
    )
    expect(host.querySelector('[data-slot="task-key"]')?.textContent).toBe('T-412')
    expect(host.querySelector('a')?.getAttribute('href')).toBe('/tasks/T-412')
  })

  test('ProjectKeyField edits project key and shows the engine validation error', async () => {
    const project: Project = {
      name: 'Theuth',
      key: 'T',
      description: null,
      status: 'active',
      icon: null,
      color: null,
      created_ms: 1,
      metadata: {},
      implicit: false,
    }
    env.projectUpdate.mockRejectedValueOnce(new Error('project key "OPS" is already used by project "ops"'))

    const host = await mount(createElement(ProjectKeyField, { project }))
    const input = host.querySelector<HTMLInputElement>('#project-key')!
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
    await act(async () => {
      set.call(input, 'OPS')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    const saveBtn = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('Save key'))!
    expect(saveBtn.disabled).toBe(false)
    await act(async () => saveBtn.click())
    await vi.waitFor(() => {
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('project key "OPS" is already used by project "ops"')
    })
  })
})

describe('route resolution for task and item keys', () => {
  test('theuth://tasks/T-412, UUID URLs, and theuth://items/T-7 resolve to their routes', () => {
    const byKey = parseTheuthHref('theuth://tasks/T-412')
    expect(byKey).toEqual({ href: 'theuth://tasks/T-412', kind: 'tasks', id: 'T-412', locator: null, sha8: null })
    expect(routeOf(byKey!)).toEqual({ to: '/tasks/$id', params: { id: 'T-412' }, search: {} })

    const byUuid = parseTheuthHref(`theuth://tasks/${SAMPLE_UUID}`)
    expect(byUuid).not.toBeNull()
    expect(routeOf(byUuid!)).toEqual({ to: '/tasks/$id', params: { id: SAMPLE_UUID }, search: {} })

    const byItem = parseTheuthHref('theuth://items/T-7')
    expect(byItem).toEqual({ href: 'theuth://items/T-7', kind: 'items', id: 'T-7', locator: null, sha8: null })
    expect(routeOf(byItem!)).toEqual({ to: '/tasks', search: { view: 'items', item: 'T-7' } })

    // Task/item key links stay inline and are not collected as numbered citation footnotes.
    expect(collectCitations('See [T-412](theuth://tasks/T-412) and [note](theuth://notes/n1)')).toEqual(['theuth://notes/n1'])
  })
})

describe('linkifier: resolved vs unknown keys', () => {
  const RESOLVED: Record<string, ResolvedKey> = {
    'T-12': { kind: 'task', id: 'uuid-12', key: 'T-12', title: 'Fix sync race' },
    'T-7': { kind: 'item', id: 'uuid-7', key: 'T-7', title: 'Task keys rollout' },
  }

  test('extractCandidateTaskKeys skips code blocks, inline code, links, URLs, and -I tokens', () => {
    const md = [
      'Check T-12 and NOPE-999 and T-7 and legacy T-I7.',
      'Inline `T-88` and [T-77](https://example.com) and https://example.com/T-66.',
      '```ts',
      'const ignored = "T-55"',
      '```',
    ].join('\n')
    expect(extractCandidateTaskKeys(md)).toEqual(['T-12', 'NOPE-999', 'T-7'])
  })

  test('linkifyTaskKeysMarkdown links resolved keys only and never links unknown or -I keys', () => {
    const out = linkifyTaskKeysMarkdown('Done T-12, see T-7, ignore NOPE-999, T-I7, and `T-12`.', RESOLVED)
    expect(out).toContain('[T-12](theuth://tasks/T-12 "Fix sync race")')
    expect(out).toContain('[T-7](theuth://items/T-7 "Task keys rollout")')
    expect(out).toContain('ignore NOPE-999, T-I7,')
    expect(out).not.toContain('theuth://tasks/NOPE-999')
    expect(out).not.toContain('theuth://items/T-I7')
    expect(out).toContain('and `T-12`.')
  })

  test('TaskKeyText renders links for resolved keys and plain text for unknown keys', async () => {
    const segs = splitTextWithTaskKeys('Merged T-12 (see NOPE-999) under T-7', RESOLVED)
    expect(segs.filter((s) => s.kind === 'key').map((s) => s.token)).toEqual(['T-12', 'T-7'])

    const host = await mount(createElement(TaskKeyText, { text: 'Merged T-12 (see NOPE-999) under T-7', resolved: RESOLVED }))
    const links = [...host.querySelectorAll<HTMLAnchorElement>('a[data-task-key-link]')]
    expect(links.map((a) => [a.dataset.taskKeyLink, a.getAttribute('href')])).toEqual([
      ['T-12', '/tasks/T-12'],
      ['T-7', '/tasks?view=items&item=T-7'],
    ])
    expect(host.textContent).toContain('NOPE-999')
    expect(host.querySelector('a[data-task-key-link="NOPE-999"]')).toBeNull()
  })

  test('note editor ProseMirror plugin decorates resolved keys only and skips code blocks/marks', () => {
    const schema = new Schema({
      nodes: {
        doc: { content: 'block+' },
        paragraph: { group: 'block', content: 'inline*' },
        codeBlock: { group: 'block', content: 'text*', code: true },
        text: { group: 'inline' },
      },
      marks: {
        code: {},
        link: { attrs: { href: { default: '' } } },
      },
    })
    const doc = schema.nodes.doc.create(null, [
      schema.nodes.paragraph.create(null, [
        schema.text('Track T-12 and unknown ZZ-404 and '),
        schema.text('T-12', [schema.marks.code.create()]),
      ]),
      schema.nodes.codeBlock.create(null, schema.text('T-12 inside code block')),
    ])
    expect(collectDocCandidateKeys(doc)).toEqual(['T-12', 'ZZ-404'])
    const decos = buildTaskKeyDecorations(doc, RESOLVED)
    const all = decos.find()
    expect(all).toHaveLength(1)
    expect(doc.textBetween(all[0]!.from, all[0]!.to)).toBe('T-12')
  })
})
