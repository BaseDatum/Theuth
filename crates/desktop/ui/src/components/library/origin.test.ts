import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { Discovery } from '@/rpc/discovery'
import { useUserTerminals } from '@/store/terminals'
import { type UseLibraryItemsResult, useLibraryItems } from './useLibraryItems'

type NavigateArg = { to: string; params?: unknown; search?: Record<string, unknown> }
const state = vi.hoisted(() => ({ navigate: vi.fn<(arg: NavigateArg) => void>() }))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => state.navigate,
}))

const discovery: Discovery = { phase: 'legacy', capabilities: null, document: null, unavailable: new Set<string>() }

vi.mock('@/store/connection', () => ({
  useConnection: <T,>(selector: (s: { discovery: Discovery }) => T): T => selector({ discovery }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))

const doc = (id: string, kind: string) => ({ id, kind, title: `${kind} ${id}`, bytes: 1, project: null, updated_ms: 1n })
const noteDocs = [doc('note-1', 'note'), doc('board-1', 'board')]
const fixtures: Record<string, unknown> = {
  list_sessions: [],
  list_artifacts: [
    { call_id: 'call-1', session: 's', name: 'a.pdf', title: 'Artifact', version: 1, created_at: 1, bytes: 1, kind: 'pdf' },
  ],
  knowledge_list: [{ id: 'k/one', title: 'Know', type: 'concept', tags: [], status: 'tidy' }],
  list_skills: [{ name: 'my-skill', description: 'd', always: false, repo: null }],
  deck_list: [{ id: 'deck-1', title: 'Deck', state: 'live', section_count: 1, updated_ms: 1n }],
  notebook_list: [{ doc: { id: 'nb-1', title: 'NB', updated_ms: 1n }, sources: 1, notes: 1 }],
  meeting_list: [{ id: 'meet-1', title: 'Meeting', state: 'done', started_at: '2026-01-01T00:00:00Z' }],
  brief_list: [{ id: 'brief-1', title: 'Brief', uses: 0, bullets: [], tags: [], created_at: '2026-01-01T00:00:00Z' }],
  terminal_history_list: {
    records: [{ id: 'hist-1', name: 'cargo', command: 'cargo', state: 'settled', exit: 'exited 0', exit_code: 0, updated_ms: 1n }],
  },
  mesh_status: { self_id: 'self', self_name: 'local', peers: [] },
}
const wb = [doc('wb-1', 'whiteboard')]

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () =>
    new Proxy(
      {},
      {
        get: (_t, name: string) => {
          if (name === 'then') return undefined
          if (name === 'engine_shell') return async () => ({ engine: 'self', shell: 'term-new' })
          if (name === 'doc_list') {
            return async (kind: string) => (kind === 'whiteboard' ? wb : noteDocs.filter((d) => d.kind === kind))
          }
          return async () => fixtures[name] ?? []
        },
      },
    ),
}))
vi.mock('@/lib/ask-rpc', async (original) => ({
  ...(await original<typeof import('@/lib/ask-rpc')>()),
  useAskApi: () => ({
    notebook_ask_list: async () => [{ session: 'ask-1', question: 'Why', scope: [], done: true, created_ms: 1 }],
  }),
}))
vi.mock('@/components/chat/ProjectPicker', () => ({ useProjects: () => [] }))
vi.mock('@/lib/project-style', async (original) => ({
  ...(await original<typeof import('@/lib/project-style')>()),
  useProjectStyles: () => ({}),
}))
vi.mock('@/lib/popout', () => ({ POPOUT: false, canPopout: () => false, isPopout: () => false, openPopout: vi.fn() }))

let unmount = async () => {}
beforeEach(() => {
  state.navigate.mockReset()
  useUserTerminals.setState({ terminals: [{ engine: 'self', shell: 'term-1', name: 'local terminal', node: 'local' }] })
})
afterEach(async () => {
  await unmount()
  useUserTerminals.setState({ terminals: [] })
})

async function renderItems(origin: boolean): Promise<UseLibraryItemsResult> {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  let latest: UseLibraryItemsResult | null = null
  function Probe() {
    latest = useLibraryItems({ origin, activeTypes: new Set(['terminal']) })
    return null
  }
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(Probe)))
  })
  // Every source's query settles (each answers from `fixtures`) once its rows are in.
  await vi.waitFor(() => {
    if (!latest!.items.some((r) => r.key === 'terminal:history:hist-1' || r.key === 'terminal:node:self')) throw new Error('rows pending')
    if (!latest!.items.some((r) => r.key === 'brief:brief-1')) throw new Error('rows pending')
  })
  return latest!
}

/** Every source's `open()` and the route it must land on, keyed by row key. */
const EXPECTED: Record<string, { to: string; params?: Record<string, string> }> = {
  'artifact:call-1': { to: '/artifacts/$callId', params: { callId: 'call-1' } },
  'knowledge:k/one': { to: '/knowledge/$', params: { _splat: 'k/one' } },
  'skill:my-skill': { to: '/skills/$name', params: { name: 'my-skill' } },
  'note:note-1': { to: '/notes/$id', params: { id: 'note-1' } },
  'board:board-1': { to: '/notes/$id', params: { id: 'board-1' } },
  'whiteboard:wb-1': { to: '/whiteboards/$id', params: { id: 'wb-1' } },
  'deck:deck-1': { to: '/decks/$id', params: { id: 'deck-1' } },
  'notebook:nb-1': { to: '/notebooks/$id', params: { id: 'nb-1' } },
  'ask:ask-1': { to: '/ask/$session', params: { session: 'ask-1' } },
  'meeting:meet-1': { to: '/meetings/$id', params: { id: 'meet-1' } },
  'brief:brief-1': { to: '/meetings/briefs' },
  'terminal:history:hist-1': { to: '/terminals/$id', params: { id: 'hist-1' } },
  'terminal:session:self:term-1': { to: '/terminal/$engine/$shell', params: { engine: 'self', shell: 'term-1' } },
}

describe('Library page rows carry the Library origin', () => {
  for (const [key, want] of Object.entries(EXPECTED)) {
    test(`open() of ${key} -> ${want.to} with from=library`, async () => {
      const { items } = await renderItems(true)
      const row = items.find((r) => (r.key ?? `${r.type}:${r.id}`) === key)
      expect(row, `row ${key}`).toBeDefined()
      row!.open()
      expect(state.navigate).toHaveBeenCalledTimes(1)
      const arg = state.navigate.mock.calls[0]![0]
      expect(arg.to).toBe(want.to)
      if (want.params) expect(arg.params).toEqual(want.params)
      expect(arg.search).toMatchObject({ from: 'library' })
    })
  }

  test('a live terminal opens full-page on /terminal/$engine/$shell, never as a /c/<chat> inset', async () => {
    const { items } = await renderItems(true)
    items.find((r) => r.key === 'terminal:session:self:term-1')!.open()
    const tos = state.navigate.mock.calls.map((c) => c[0].to)
    expect(tos).toEqual(['/terminal/$engine/$shell'])
    expect(state.navigate.mock.calls[0]![0]).toMatchObject({ search: { name: 'local terminal', from: 'library' } })
  })

  test('launching a node shell lands full-page on its terminal route with the origin', async () => {
    const { items } = await renderItems(true)
    items.find((r) => r.key === 'terminal:node:self')!.open()
    await vi.waitFor(() => expect(state.navigate).toHaveBeenCalled())
    const tos = state.navigate.mock.calls.map((c) => c[0].to)
    expect(tos).toEqual(['/terminal/$engine/$shell'])
    expect(state.navigate.mock.calls[0]![0]).toMatchObject({
      params: { engine: 'self', shell: 'term-new' },
      search: { from: 'library' },
    })
  })

  test('without the origin option (tile / popover) rows navigate exactly as before', async () => {
    const { items } = await renderItems(false)
    items.find((r) => r.key === 'note:note-1')!.open()
    expect(state.navigate).toHaveBeenCalledWith({ to: '/notes/$id', params: { id: 'note-1' } })
  })
})
