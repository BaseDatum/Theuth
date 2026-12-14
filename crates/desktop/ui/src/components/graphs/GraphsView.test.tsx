import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { GraphDetail, GraphSpec, GraphSummary } from '@/rpc/bindings/method.tasks.output'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { flush } from '../settings/link-test-kit'

if (!('fonts' in document)) {
  Object.defineProperty(document, 'fonts', { value: { ready: Promise.resolve() }, configurable: true })
}

const notify = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }))
const listeners = vi.hoisted(() => new Set<(event: { type: 'GraphChanged'; name: string }) => void>())
const api = vi.hoisted(() => ({
  'graphs.list': vi.fn(),
  'graphs.get': vi.fn(),
  'graphs.approve': vi.fn(),
  'graphs.discard': vi.fn(),
}))
const navSpy = vi.hoisted(() => vi.fn())

vi.mock('elkjs/lib/elk-api.js', async () => {
  const { default: BundledELK } = await import('elkjs/lib/elk.bundled.js')
  return {
    default: class extends BundledELK {
      constructor() {
        super()
      }
    },
  }
})
vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children: unknown }) => createElement('a', null, children as never),
  useNavigate: () => navSpy,
}))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/store/sessions', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  on: (_topic: string, _type: string, cb: (event: { type: 'GraphChanged'; name: string }) => void) => {
    listeners.add(cb)
    return () => listeners.delete(cb)
  },
}))
vi.mock('@xyflow/react', () => ({
  ReactFlowProvider: ({ children }: { children: unknown }) => createElement('div', { 'data-rf-provider': '1' }, children as never),
  ReactFlow: ({
    nodes,
    edges,
  }: {
    nodes: { id: string; data: { model: { kind: string; id: string; isCurrent?: boolean; holder?: string | null } } }[]
    edges: { id: string; data: { model: { edgeKey: string; label: string }; route: unknown[] | null } }[]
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
          },
          n.id,
        ),
      ),
      edges.map((e) =>
        createElement(
          'div',
          { key: e.id, 'data-edge-key': e.data.model.edgeKey, 'data-has-elk-route': e.data.route ? 'true' : 'false' },
          e.data.model.label,
        ),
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

const { GraphsView } = await import('./GraphsView')

const BUILTIN_NAMES = [
  ['freeform', 'Freeform', 'Today’s routing — no fixed stages.', ['general', 'freeform']],
  ['simple', 'Simple', 'One doer executes, one reviewer checks.', ['general', 'simple']],
  ['software-fix', 'Software fix', 'Prepare worktree, build fix, run gate, merge on the same tree.', ['software', 'bugfix']],
  ['software-feature', 'Software feature', 'Build, gate, review on the same tree, merge, release check.', ['software', 'code-change']],
  ['release', 'Release', 'Prepare worktree, cut release, verify smoke check, user approval, publish.', ['software', 'release']],
  ['research', 'Research', 'Investigate, write up findings, and hand to the user to read.', ['research', 'analysis']],
  ['content', 'Content', 'Draft, edit, and get user sign-off on written content.', ['content', 'writing']],
  ['errand', 'Errand', 'Execute an errand and confirm completion with the user.', ['errand', 'ops', 'personal']],
] as const

function builtinSummary([name, title, description, tags]: (typeof BUILTIN_NAMES)[number]): GraphSummary {
  return {
    name,
    title,
    description,
    for: [...tags],
    status: 'builtin',
    latest_version: null,
    pending_edit: false,
    builtin: true,
    error: null,
    proposed_by: null,
  }
}

function makeSimpleSpec(name: string, title: string, status: 'draft' | 'approved' = 'approved'): GraphSpec {
  return {
    name,
    title,
    description: `${title} workflow`,
    for: ['general'],
    status,
    proposed_by: status === 'draft' ? 'agent:eng-lead' : null,
    params: {},
    requires: [],
    lock: null,
    cleanup: true,
    start: name === 'freeform' ? null : 'do',
    stages:
      name === 'freeform'
        ? []
        : [
            {
              id: 'do',
              role: 'doer',
              verdict: false,
              action: null,
              tools_profile: 'build',
              tree: null,
              brief: 'Execute the task.',
              next: [{ when: [{ kind: 'done' }], to: 'check', limit: null, over: null }],
            },
            {
              id: 'check',
              role: 'reviewer',
              verdict: true,
              action: null,
              tools_profile: 'review',
              tree: null,
              brief: 'Check the result.',
              next: [
                { when: [{ kind: 'accept' }], to: 'end', limit: null, over: null },
                { when: [{ kind: 'send_back' }], to: 'do', limit: 2, over: 'manager' },
              ],
            },
          ],
    body: `Guidance for ${name}.`,
  }
}

function detailOf(summary: GraphSummary, extra?: Partial<GraphDetail>): GraphDetail {
  const spec = summary.status === 'broken' ? null : makeSimpleSpec(summary.name, summary.title, summary.status === 'draft' ? 'draft' : 'approved')
  return {
    summary,
    version: summary.status === 'approved' ? summary.latest_version : summary.status === 'builtin' && summary.name !== 'freeform' ? 0 : null,
    graph: spec,
    stages: spec?.stages ?? [],
    text: `---\ntitle: ${summary.title}\n---\n`,
    sha256: 'abc123',
    mermaid: null,
    pending_diff: null,
    latest_approved: summary.latest_version != null ? { version: summary.latest_version, sha256: 'old', approved_by: 'user', approved_ms: 1 } : null,
    ...extra,
  }
}

const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })

/** Wait for an async effect to land (the shared shiki loads its YAML grammar as a chunk), flushing React in `act`. */
async function until(done: () => boolean, ms = 10_000): Promise<boolean> {
  for (let waited = 0; !done(); waited += 25) {
    if (waited > ms) return false
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25))
    })
  }
  return true
}

let unmount = async () => {}
async function mount(selectedName?: string): Promise<HTMLElement> {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () =>
    root.render(createElement(QueryClientProvider, { client: qc, children: createElement(GraphsView, { selectedName }) })),
  )
  await flush()
  unmount = () => act(async () => root.unmount())
  return host
}

beforeEach(() => {
  useConnection.setState({ discovery: legacy() })
  listeners.clear()
  navSpy.mockReset()
  api['graphs.list'].mockReset()
  api['graphs.get'].mockReset()
  api['graphs.approve'].mockReset()
  api['graphs.discard'].mockReset()
})

afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

describe('GraphsView (243 §3 E)', () => {
  test('renders every built-in graph with Built-in status and draws stage diagram', async () => {
    const builtins = BUILTIN_NAMES.map(builtinSummary)
    api['graphs.list'].mockResolvedValue(builtins)
    api['graphs.get'].mockImplementation(async (name: string) => {
      const s = builtins.find((b) => b.name === name)!
      return detailOf(s)
    })

    const host = await mount('software-feature')
    for (const [name, title] of BUILTIN_NAMES) {
      const row = host.querySelector(`[data-graph-row="${name}"]`)
      expect(row, `expected built-in row for ${name}`).not.toBeNull()
      expect(row?.textContent).toContain(title)
      expect(row?.textContent).toContain('Built-in')
    }
    expect(host.querySelector('[data-slot="graph-diagram"]')).not.toBeNull()
    expect(host.querySelector('[data-stage-id="do"]')).not.toBeNull()
    expect(host.querySelector('[data-stage-id="check"]')).not.toBeNull()
    expect(host.querySelector('[data-edge-key="check>do"]')?.textContent).toContain('send_back')
  })

  test('approving a draft calls graphs.approve and the graph becomes fileable', async () => {
    const draftSummary: GraphSummary = {
      name: 'custom-qa',
      title: 'Custom QA',
      description: 'Agent drafted QA pipeline',
      for: ['qa'],
      status: 'draft',
      latest_version: null,
      pending_edit: false,
      builtin: false,
      error: null,
      proposed_by: 'agent:eng-lead',
    }
    const approvedSummary: GraphSummary = {
      ...draftSummary,
      status: 'approved',
      latest_version: 1,
      proposed_by: null,
    }

    let current = draftSummary
    api['graphs.list'].mockImplementation(async () => [current])
    api['graphs.get'].mockImplementation(async () => detailOf(current))
    api['graphs.approve'].mockImplementation(async () => {
      current = approvedSummary
      return detailOf(approvedSummary, { version: 1 })
    })

    const host = await mount('custom-qa')
    expect(host.querySelector('[data-slot="graph-fileable"]')?.textContent).toBe('Not fileable')
    expect(host.querySelector('[data-slot="graph-detail"] [data-slot="graph-status"]')?.textContent).toBe('Draft')

    const approveBtn = [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Approve')
    expect(approveBtn).toBeDefined()

    await act(async () => {
      approveBtn!.click()
    })
    await flush()

    expect(api['graphs.approve']).toHaveBeenCalledWith('custom-qa')
    expect(host.querySelector('[data-slot="graph-fileable"]')?.textContent).toBe('Fileable')
    expect(host.querySelector('[data-slot="graph-detail"] [data-slot="graph-status"]')?.textContent).toBe('Approved v1')
    const approveAfter = [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Approve')
    expect(approveAfter).toBeUndefined()
  })

  test('pending edit shows unified diff against approved version and Discard calls graphs.discard', async () => {
    const pendingSummary: GraphSummary = {
      name: 'software-feature',
      title: 'Software feature',
      description: 'Edited version',
      for: ['software'],
      status: 'pending',
      latest_version: 2,
      pending_edit: true,
      builtin: true,
      error: null,
      proposed_by: 'agent:eng-lead',
    }
    const diff = '--- software-feature (approved)\n+++ software-feature (pending)\n@@ -1,2 +1,2 @@\n-limit: 2\n+limit: 3'
    api['graphs.list'].mockResolvedValue([pendingSummary])
    api['graphs.get'].mockResolvedValue(detailOf(pendingSummary, { pending_diff: diff }))
    api['graphs.discard'].mockResolvedValue({ name: 'software-feature', action: 'reverted', cancelled_task_id: null })

    const host = await mount('software-feature')
    const diffEl = host.querySelector('[data-slot="graph-pending-diff"]')
    expect(diffEl).not.toBeNull()
    expect(diffEl?.textContent).toContain('-limit: 2')
    expect(diffEl?.textContent).toContain('+limit: 3')

    const discardBtn = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('Revert to v2'))
    expect(discardBtn).toBeDefined()
    await act(async () => {
      discardBtn!.click()
    })
    await flush()
    expect(api['graphs.discard']).toHaveBeenCalledWith('software-feature')
  })

  test('definition file source renders highlighted YAML tokens', async () => {
    const draftSummary: GraphSummary = {
      name: 'custom-qa',
      title: 'Custom QA',
      description: 'Agent drafted QA pipeline',
      for: ['qa'],
      status: 'draft',
      latest_version: null,
      pending_edit: false,
      builtin: false,
      error: null,
      proposed_by: 'agent:eng-lead',
    }
    const text = [
      '---',
      'title: Custom QA',
      'description: Agent drafted QA pipeline',
      'status: draft',
      'stages:',
      '  do:',
      '    role: doer',
      '---',
      'Guidance for the doer.',
      '',
    ].join('\n')
    api['graphs.list'].mockResolvedValue([draftSummary])
    api['graphs.get'].mockResolvedValue(detailOf(draftSummary, { text }))

    const host = await mount('custom-qa')
    const source = host.querySelector('[data-slot="graph-source"]')
    expect(source, 'the definition file panel').not.toBeNull()
    // The file's own text is what shows before (and if) the grammar loads.
    expect(source?.textContent).toContain('title: Custom QA')

    // ...then the shared shiki (`lib/shiki.ts`, the chat-cell highlighter) renders the YAML as themed tokens.
    const keyLit = await until(() =>
      [...(source?.querySelectorAll('span.shiki') ?? [])].some((s) => s.textContent?.includes('title')),
    )
    expect(keyLit, 'YAML key `title` as a shiki token').toBe(true)
    const tokens = [...(source?.querySelectorAll('span.shiki') ?? [])]
    expect(tokens.length).toBeGreaterThan(3)
    expect(tokens.every((t) => t.getAttribute('style')?.includes('--shiki-light'))).toBe(true)
    // Nothing is dropped on the way through the highlighter.
    expect(source?.textContent).toContain('role: doer')
    expect(source?.textContent).toContain('Guidance for the doer.')
  })

  test('subscribes to graphs.changed@1 and refreshes list live', async () => {
    api['graphs.list'].mockResolvedValue([builtinSummary(BUILTIN_NAMES[0])])
    api['graphs.get'].mockResolvedValue(detailOf(builtinSummary(BUILTIN_NAMES[0])))

    await mount('freeform')
    expect(api['graphs.list']).toHaveBeenCalledTimes(1)
    expect(listeners.size).toBeGreaterThan(0)

    await act(async () => {
      for (const cb of listeners) cb({ type: 'GraphChanged', name: 'custom-qa' })
    })
    await flush()

    expect(api['graphs.list'].mock.calls.length).toBeGreaterThanOrEqual(2)
  })

  test('diagram keeps all stages and routed edges after ELK layout settles and query refetches', async () => {
    const simple = builtinSummary(BUILTIN_NAMES[1])
    api['graphs.list'].mockResolvedValue([simple])
    api['graphs.get'].mockImplementation(async () => detailOf(simple))

    const host = await mount('simple')
    // Let the async ELK layout settle (and flush React state updates).
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20))
    })
    await flush()

    for (const id of ['do', 'check', 'end', '@manager']) {
      expect(host.querySelector(`[data-stage-id="${id}"]`), `node ${id} after ELK`).not.toBeNull()
    }
    for (const edgeKey of ['do>check', 'check>end', 'check>do']) {
      const el = host.querySelector(`[data-edge-key="${edgeKey}"]`)
      expect(el, `edge ${edgeKey} after ELK`).not.toBeNull()
      expect(el?.getAttribute('data-has-elk-route'), `ELK route for ${edgeKey}`).toBe('true')
    }

    // Trigger a live refetch and confirm the diagram stays populated.
    await act(async () => {
      for (const cb of listeners) cb({ type: 'GraphChanged', name: 'simple' })
    })
    await flush()

    for (const id of ['do', 'check', 'end', '@manager']) {
      expect(host.querySelector(`[data-stage-id="${id}"]`), `node ${id} after refetch`).not.toBeNull()
    }
  })
})
