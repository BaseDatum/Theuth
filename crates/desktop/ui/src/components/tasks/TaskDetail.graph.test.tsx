import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { Task, TaskEvent } from '@/rpc/bindings/method.roster.output'
import type { GraphDetail, GraphSpec } from '@/rpc/bindings/method.tasks.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import { flush } from '../settings/link-test-kit'

const env = vi.hoisted(() => ({
  task: undefined as Task | undefined,
  events: [] as TaskEvent[],
  detail: undefined as GraphDetail | undefined,
}))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children: unknown }) => createElement('a', null, children as never),
  useNavigate: () => () => {},
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => false }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({
    'graphs.get': async () => env.detail,
  }),
}))
vi.mock('@/store/sessions', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  on: () => () => {},
}))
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
vi.mock('@xyflow/react', () => ({
  ReactFlowProvider: ({ children }: { children: unknown }) => createElement('div', null, children as never),
  ReactFlow: ({
    nodes,
    edges,
  }: {
    nodes: { id: string; data: { model: { isCurrent?: boolean; holder?: string | null } } }[]
    edges: { id: string; data: { model: { edgeKey: string; label: string } } }[]
  }) =>
    createElement(
      'div',
      { 'data-rf-canvas': '1' },
      nodes.map((n) =>
        createElement(
          'div',
          {
            key: n.id,
            'data-stage-id': n.id,
            'data-current-stage': n.data.model.isCurrent ? 'true' : undefined,
            'data-stage-holder': n.data.model.holder ?? undefined,
          },
          n.id,
        ),
      ),
      edges.map((e) =>
        createElement('div', { key: e.id, 'data-edge-key': e.data.model.edgeKey }, e.data.model.label),
      ),
    ),
  Background: () => null,
  BackgroundVariant: { Dots: 'dots' },
  Controls: () => null,
  ControlButton: () => null,
  BaseEdge: () => null,
  EdgeLabelRenderer: ({ children }: { children: unknown }) => createElement('div', null, children as never),
  Handle: () => null,
  Position: { Left: 'left', Right: 'right', Bottom: 'bottom' },
  getSmoothStepPath: () => ['', 0, 0],
  useReactFlow: () => ({ fitView: () => Promise.resolve(true) }),
}))
vi.mock('./queries', () => {
  const idle = { data: undefined, isPending: false, isError: false }
  const mut = { mutate: () => {}, isPending: false }
  return {
    keys: { tasks: ['tasks'] },
    useTask: () => ({ ...idle, data: env.task }),
    useTaskEvents: () => ({ ...idle, data: env.events }),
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

const FEATURE_SPEC: GraphSpec = {
  name: 'software-feature',
  title: 'Software feature',
  description: 'Build, gate, review, merge',
  for: ['software'],
  status: 'approved',
  proposed_by: null,
  params: { repo: { required: true, default: null, pattern: null, description: null } },
  requires: [],
  lock: 'cargo',
  cleanup: true,
  start: 'prepare',
  stages: [
    {
      id: 'prepare',
      role: null,
      verdict: false,
      action: { kind: 'worktree', repo: '/repo', ref: 'main' },
      tools_profile: null,
      tree: { kind: 'new' },
      brief: null,
      next: [{ when: [{ kind: 'exit_ok' }], to: 'build', limit: null, over: null }],
    },
    {
      id: 'build',
      role: 'builder',
      verdict: false,
      action: null,
      tools_profile: 'build',
      tree: { kind: 'same_as', stage: 'prepare' },
      brief: 'Build it',
      next: [{ when: [{ kind: 'done' }], to: 'gate', limit: null, over: null }],
    },
    {
      id: 'gate',
      role: null,
      verdict: false,
      action: { kind: 'run', run: 'just check', cwd: { kind: 'tree' }, timeout_secs: 1800, environments: [] },
      tools_profile: null,
      tree: null,
      brief: null,
      next: [
        { when: [{ kind: 'exit_ok' }], to: 'review', limit: null, over: null },
        { when: [{ kind: 'exit_fail' }], to: 'build', limit: 2, over: 'manager' },
      ],
    },
    {
      id: 'review',
      role: 'reviewer',
      verdict: true,
      action: null,
      tools_profile: 'review',
      tree: { kind: 'same_as', stage: 'prepare' },
      brief: 'Review it',
      next: [
        { when: [{ kind: 'accept' }], to: 'end', limit: null, over: null },
        { when: [{ kind: 'send_back' }], to: 'build', limit: 2, over: 'manager' },
      ],
    },
  ],
  body: '',
}

const task = (t: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 't-graph-1',
    title: 'Add execution graph UI',
    brief: '',
    done_when: null,
    attachments: [],
    owner: { type: 'agent', name: 'builder-1' },
    state: 'review',
    reviewer: { type: 'agent', name: 'rv-1' },
    blockers: [],
    blocks: [],
    parent: null,
    project: 'theuth',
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
    priority: 'medium',
    resolved_blockers: [],
    graph: null,
    stage: null,
    params: {},
    assign: {},
    rounds: {},
    tree: null,
    ...t,
  })

let unmount = async () => {}
async function mount(t: Task, events: TaskEvent[] = []): Promise<HTMLElement> {
  env.task = t
  env.events = events
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () =>
    root.render(createElement(QueryClientProvider, { client: qc, children: createElement(TaskDetail, { id: t.id }) })),
  )
  await flush()
  unmount = () => act(async () => root.unmount())
  return host
}

beforeEach(() => {
  localStorage.clear()
  env.detail = {
    summary: {
      name: 'software-feature',
      title: 'Software feature',
      description: 'Build, gate, review, merge',
      for: ['software'],
      status: 'approved',
      latest_version: 3,
      pending_edit: false,
      builtin: true,
      error: null,
      proposed_by: null,
    },
    version: 3,
    graph: FEATURE_SPEC,
    stages: FEATURE_SPEC.stages,
    text: '',
    sha256: 'deadbeef',
    mermaid: null,
    pending_diff: null,
    latest_approved: null,
  }
})

afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

describe('TaskDetail graph section (243 §3 E)', () => {
  test('shows pinned graph, current stage highlighted, rounds per back edge, holder, and tree', async () => {
    const events: TaskEvent[] = [
      { at_ms: 10, actor: 'system', field: 'stage', before: 'prepare', after: 'build', session: null },
      { at_ms: 11, actor: 'system', field: 'holder', before: null, after: 'builder-1 (role builder, least loaded)', session: null },
      { at_ms: 20, actor: 'system', field: 'stage', before: 'gate', after: 'review', session: null },
      { at_ms: 21, actor: 'system', field: 'holder', before: null, after: 'rv-1 (role reviewer, least loaded)', session: null },
    ]
    const host = await mount(
      task({
        graph: 'software-feature@3',
        stage: 'review',
        rounds: { 'gate>build': 1, 'review>build': 1 },
        tree: { engine: 'm333', path: '/data/trees/t-graph-1', branch: 'feat/graphs', head: '1234567890abcdef' },
      }),
      events,
    )

    const section = host.querySelector('[data-slot="task-graph-section"]')
    expect(section).not.toBeNull()
    expect(section?.textContent).toContain('software-feature@3')
    expect(section?.querySelector('[data-slot="task-current-stage"]')?.textContent).toBe('review')
    expect(section?.querySelector('[data-slot="task-stage-holder"]')?.textContent).toBe('rv-1')
    expect(section?.querySelector('[data-round-edge="gate>build"]')?.textContent).toContain('1/2')
    expect(section?.querySelector('[data-round-edge="review>build"]')?.textContent).toContain('1/2')
    expect(section?.querySelector('[data-slot="task-stage-tree"]')?.textContent).toContain('/data/trees/t-graph-1')
    expect(section?.querySelector('[data-slot="task-stage-tree"]')?.textContent).toContain('feat/graphs')
    expect(section?.querySelector('[data-slot="task-stage-tree"]')?.textContent).toContain('1234567')
    expect(section?.querySelector('[data-stage-id="review"][data-current-stage="true"]')).not.toBeNull()
    expect(section?.querySelector('[data-stage-id="build"][data-stage-holder="builder-1"]')).not.toBeNull()
  })

  test('freeform tasks show no graph section', async () => {
    const host = await mount(task({ graph: null, stage: null }))
    expect(host.querySelector('[data-slot="task-graph-section"]')).toBeNull()
  })
})
