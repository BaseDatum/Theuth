import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Terminal } from 'lucide-react'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { Discovery } from '@/rpc/discovery'
import { useUserTerminals } from '@/store/terminals'
import { type LibrarySource, librarySources } from './librarySources'
import { terminalsSource } from './sources/terminals'
import { type UseLibraryItemsResult, useLibraryItems } from './useLibraryItems'

const state = vi.hoisted(() => ({
  discovery: {
    phase: 'connecting',
    capabilities: null,
    document: null,
    unavailable: new Set<string>(),
  } as Discovery,
  navigate: vi.fn(),
  terminalsList: vi.fn(async (): Promise<unknown[]> => []),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => state.navigate,
}))

vi.mock('@/store/connection', () => ({
  useConnection: <T,>(selector: (s: { discovery: Discovery }) => T): T =>
    selector({ discovery: state.discovery }),
}))

vi.mock('@/rpc/capabilities', () => ({
  useQuerySupport: () => state.discovery.phase === 'legacy',
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({
    list_sessions: vi.fn(async () => []),
    list_artifacts: vi.fn(async () => []),
    knowledge_list: vi.fn(async () => []),
    list_skills: vi.fn(async () => []),
    doc_list: vi.fn(async () => []),
    deck_list: vi.fn(async () => []),
    mesh_status: vi.fn(async () => ({ self_id: 'self', self_name: 'local', peers: [] })),
    notebook_list: vi.fn(async () => []),
    meeting_list: vi.fn(async () => []),
    brief_list: vi.fn(async () => []),
    terminals_list: state.terminalsList,
  }),
}))

vi.mock('@/lib/ask-rpc', async (original) => ({
  ...(await original<typeof import('@/lib/ask-rpc')>()),
  useAskApi: () => ({
    notebook_ask_list: vi.fn(async () => []),
  }),
}))

vi.mock('@/components/chat/ProjectPicker', () => ({
  useProjects: () => [],
}))

vi.mock('@/lib/project-style', async (original) => ({
  ...(await original<typeof import('@/lib/project-style')>()),
  useProjectStyles: () => ({}),
}))

vi.mock('@/lib/popout', () => ({
  POPOUT: false,
  canPopout: () => false,
  isPopout: () => false,
  openPopout: vi.fn(),
}))

let unmount = async () => {}

function makeDiscovery(phase: Discovery['phase']): Discovery {
  return {
    phase,
    capabilities: null,
    document: null,
    unavailable: new Set(),
  }
}

beforeEach(() => {
  state.discovery = makeDiscovery('legacy')
  state.navigate.mockReset()
  state.terminalsList.mockReset()
  state.terminalsList.mockResolvedValue([])
  useUserTerminals.setState({ terminals: [] })
})

afterEach(async () => {
  await unmount()
  useUserTerminals.setState({ terminals: [] })
})

describe('useLibraryItems and source adapters', () => {
  test('calls all source hooks unconditionally when capabilities toggle (Rules of Hooks)', async () => {
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    let latest: UseLibraryItemsResult | null = null

    function Probe() {
      latest = useLibraryItems({ sources: librarySources })
      return null
    }

    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }

    // First render: capabilities unsupported (`connecting` -> `supports()` returns false)
    state.discovery = makeDiscovery('connecting')
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe)))
    })
    expect(latest).not.toBeNull()
    expect(latest!.availableTypes).toEqual([])

    // Second render: capabilities become available (`legacy` -> `supports()` returns true)
    // Would throw a React Rules-of-Hooks error if any `useQuerySupport` was short-circuited behind `&&`.
    state.discovery = makeDiscovery('legacy')
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe)))
    })
    expect(latest!.availableTypes.length).toBeGreaterThan(0)

    // Third render: capabilities drop again
    state.discovery = makeDiscovery('connecting')
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe)))
    })
    expect(latest!.availableTypes).toEqual([])
  })

  test('terminalsSource emits sub: "live" for current terminals and merges cleanly with a second terminal source', async () => {
    useUserTerminals.setState({
      terminals: [{ engine: 'self', shell: 'term-1', name: 'local — zsh', node: 'local' }],
    })

    const fakeHistorySource: LibrarySource = {
      type: 'terminal',
      label: 'Terminals',
      icon: Terminal,
      subTypes: [{ value: 'history', label: 'History' }],
      useRows: () => ({
        rows: [
          {
            id: 'hist-1',
            type: 'terminal',
            sub: 'history',
            title: 'cargo test — past session',
            updatedAt: 1_700_000_000_000,
            open: () => {},
          },
        ],
        loading: false,
      }),
    }

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    let latest: UseLibraryItemsResult | null = null

    function Probe() {
      latest = useLibraryItems({ sources: [terminalsSource, fakeHistorySource] })
      return null
    }

    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }

    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe)))
    })

    // Both sources contribute rows, and availableTypes deduplicates 'terminal' to one chip.
    expect(latest!.availableTypes).toEqual(['terminal'])
    expect(latest!.items).toHaveLength(2)
    expect(latest!.items.find((r) => r.id === 'self:term-1')?.sub).toBe('live')
    expect(latest!.items.find((r) => r.id === 'hist-1')?.sub).toBe('history')
  })

  test("terminalsSource lists the engine's live shell after a relaunch (empty local store), once when a record names it too, and never an agent PTY job", async () => {
    state.terminalsList.mockResolvedValue([
      { id: 'term-live', opener: { kind: 'owner' }, engine: 'mac-1', command: '/bin/zsh -l', name: null },
      { id: 'term-both', opener: { kind: 'owner' }, engine: 'mac-1', command: '/bin/zsh -l', name: null },
      { id: 'j1', opener: { kind: 'agent', session: 's1' }, engine: 'mac-1', command: 'make', name: null },
    ])
    useUserTerminals.setState({ terminals: [{ engine: 'mac-1', shell: 'term-both', name: 'My Mac terminal', node: 'My Mac' }] })
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    let latest: UseLibraryItemsResult | null = null
    function Probe() {
      latest = useLibraryItems({ sources: [terminalsSource] })
      return null
    }
    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }
    state.discovery = makeDiscovery('legacy')
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe)))
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
    expect(latest!.items.map((r) => r.id).sort()).toEqual(['mac-1:term-both', 'mac-1:term-live'])
    expect(latest!.items.find((r) => r.id === 'mac-1:term-both')?.title).toBe('My Mac terminal')
    expect(latest!.items.find((r) => r.id === 'mac-1:term-live')?.title).toBe('/bin/zsh -l')
  })
})
