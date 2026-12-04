// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, Suspense, type ComponentType } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { Lens } from '@/lib/lens'
import { Route } from './c.$session'

const state = vi.hoisted(() => ({
  session: 's-new',
  search: {} as Record<string, unknown>,
  activeLens: { id: 'ws-work', name: 'Work', status: 'active', projects: ['Alpha'] } as Lens,
  leaves: [] as string[],
  focused: null as string | null,
  supported: new Set<string>(['list_sessions', 'load_session']),
  listSessions: vi.fn(),
  loadSession: vi.fn(),
  navigate: vi.fn(),
  routed: vi.fn(),
  openAcrossLenses: vi.fn(() => 'peek' as 'mount' | 'switch' | 'peek'),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  createFileRoute: () => (options: { component: ComponentType }) => ({
    options,
    useParams: () => ({ session: state.session }),
    useSearch: () => state.search,
  }),
  useNavigate: () => state.navigate,
}))

vi.mock('@/lib/lens', async (original) => ({
  ...(await original<object>()),
  useActiveLens: () => state.activeLens,
}))

vi.mock('@/lib/panes', async (original) => ({
  ...(await original<object>()),
  usePanes: (selector: (s: { leaves: string[]; focused: string | null }) => unknown) =>
    selector({ leaves: state.leaves, focused: state.focused }),
  useRoutedPane: (session: string) => state.routed(session),
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({
    list_sessions: (...args: unknown[]) => state.listSessions(...args),
    load_session: (...args: unknown[]) => state.loadSession(...args),
  }),
}))

vi.mock('@/rpc/capabilities', () => ({
  useQuerySupport: (methods: string[]) => methods.every((m) => state.supported.has(m)),
}))

vi.mock('@/lib/cross-space', async (original) => ({
  ...(await original<object>()),
  openAcrossLenses: (...args: unknown[]) => state.openAcrossLenses(...args),
}))

vi.mock('@/components/chat/Panes', () => ({
  Panes: ({ session }: { session: string | null }) =>
    h('div', { 'data-panes-session': session ?? 'none' }),
}))
vi.mock('@/components/chat/LiveSession', () => ({ LiveSession: () => null, useSessionLoad: vi.fn() }))
vi.mock('@/components/chat/NewChatPane', () => ({ NewChatPane: () => null }))
vi.mock('@/components/chat/SearchSession', () => ({ SearchSession: () => null }))
vi.mock('@/components/chat/WebFrame', () => ({ WebFrame: () => null }))
vi.mock('@/components/tiles/registry', () => ({ TILE_ICONS: {}, TILE_KINDS: {}, TileLeaf: () => null }))

async function flush() {
  for (let i = 0; i < 4; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
  }
}

async function mountRoute(qc: QueryClient, host: HTMLElement, root: ReturnType<typeof createRoot>) {
  const Component = Route.options.component!
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(Suspense, { fallback: null }, h(Component))))
  })
  for (let i = 0; i < 40 && !host.querySelector('[data-panes-session]'); i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10))
    })
  }
  await flush()
}

describe('SessionRoute resolution (joint review #1)', () => {
  let host: HTMLDivElement | null = null
  let root: ReturnType<typeof createRoot> | null = null

  afterEach(async () => {
    if (root) {
      await act(async () => root!.unmount())
      root = null
    }
    host?.remove()
    host = null
    state.session = 's-new'
    state.search = {}
    state.activeLens = { id: 'ws-work', name: 'Work', status: 'active', projects: ['Alpha'] }
    state.leaves = []
    state.focused = null
    state.supported = new Set(['list_sessions', 'load_session'])
    state.listSessions.mockReset()
    state.loadSession.mockReset()
    state.navigate.mockReset()
    state.routed.mockReset()
    state.openAcrossLenses.mockReset()
    state.openAcrossLenses.mockReturnValue('peek')
  })

  it('fetches list_sessions and exits the wait state on mobile/narrow inside a non-Main Space', async () => {
    let resolveList!: (rows: Array<{ id: string; parent: string | null; project: string | null }>) => void
    state.listSessions.mockImplementation(
      () => new Promise((r) => { resolveList = r }),
    )

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    host = document.body.appendChild(document.createElement('div'))
    root = createRoot(host)

    await mountRoute(qc, host, root)

    // Initially waiting while list_sessions is in flight: leaves=[], focused=null (mobile/narrow empty panes).
    expect(state.listSessions).toHaveBeenCalledTimes(1)
    expect(host.querySelector('[data-panes-session="none"]')).not.toBeNull()
    expect(state.routed).not.toHaveBeenCalled()

    // Once list_sessions resolves with the session in the active Space, wait state clears and mounts RoutedSessionPanes.
    await act(async () => {
      resolveList([{ id: 's-new', parent: null, project: 'Alpha' }])
    })
    await flush()

    expect(host.querySelector('[data-panes-session="s-new"]')).not.toBeNull()
    expect(state.routed).toHaveBeenCalledWith('s-new')
  })

  it('falls through to load_session when list_sessions fails instead of hanging in wait', async () => {
    state.listSessions.mockRejectedValue(new Error('rpc failed'))
    state.loadSession.mockResolvedValue({ project: 'Alpha' })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    host = document.body.appendChild(document.createElement('div'))
    root = createRoot(host)

    await mountRoute(qc, host, root)
    await flush()

    expect(state.listSessions).toHaveBeenCalledTimes(1)
    expect(state.loadSession).toHaveBeenCalledWith('s-new', null, 1)
    expect(host.querySelector('[data-panes-session="s-new"]')).not.toBeNull()
    expect(state.routed).toHaveBeenCalledWith('s-new')
  })

  it('falls through to load_session when list_sessions capability is unavailable', async () => {
    state.supported = new Set(['load_session'])
    state.loadSession.mockResolvedValue({ project: 'Alpha' })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    host = document.body.appendChild(document.createElement('div'))
    root = createRoot(host)

    await mountRoute(qc, host, root)
    await flush()

    expect(state.listSessions).not.toHaveBeenCalled()
    expect(state.loadSession).toHaveBeenCalledWith('s-new', null, 1)
    expect(host.querySelector('[data-panes-session="s-new"]')).not.toBeNull()
  })
})
