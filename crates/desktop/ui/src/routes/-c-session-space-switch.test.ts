// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
// a068: choosing a space while `/c/<chat>` is open must land on that space; only following a link into another
// space's chat auto-switches (with the "Switched to … · ← Back to …" notice). Real panes store, real lens hooks and
// real `openAcrossLenses`: only the router, the RPC and the pane renderer are stubbed.
import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, Suspense, type ComponentType } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { navigateToWorkspace } from '@/components/chat/Panes'
import { openAcrossLenses, usePeek } from '@/lib/cross-space'
import { MAIN_ID, switchSpace, switchSpaceByIndex } from '@/lib/lens'
import { usePanes } from '@/lib/panes'
import { useNotices } from '@/store/notices'
import { Route } from './c.$session'

const state = vi.hoisted(() => ({
  session: 's-sox',
  listSessions: vi.fn(),
  navigate: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  createFileRoute: () => (options: { component: ComponentType }) => ({
    options,
    useParams: () => ({ session: state.session }),
    useSearch: () => ({}),
  }),
  useNavigate: () => state.navigate,
}))

vi.mock('@/lib/panes', async (original) => ({
  ...(await original<object>()),
  useRoutedPane: () => undefined,
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({
    list_sessions: (...args: unknown[]) => state.listSessions(...args),
    load_session: () => Promise.reject(new Error('unused')),
  }),
}))

vi.mock('@/rpc/capabilities', () => ({
  useQuerySupport: (methods: string[]) => methods.every((m) => m === 'list_sessions'),
}))

vi.mock('@/components/chat/Panes', async (original) => ({
  ...(await original<object>()),
  Panes: ({ session }: { session: string | null }) => h('div', { 'data-panes-session': session ?? 'none' }),
}))
vi.mock('@/components/chat/LiveSession', () => ({ LiveSession: () => null, useSessionLoad: vi.fn() }))
vi.mock('@/components/chat/NewChatPane', () => ({ NewChatPane: () => null }))
vi.mock('@/components/chat/SearchSession', () => ({ SearchSession: () => null }))
vi.mock('@/components/chat/WebFrame', () => ({ WebFrame: () => null }))
vi.mock('@/components/tiles/registry', () => ({ TILE_ICONS: {}, TILE_KINDS: {}, TileLeaf: () => null }))

const EMPTY_LAYOUT = { schema: 1 as const, root: null, floating: [], hidden: [], views: {} }
const space = (id: string, name: string, projects: string[]) => ({
  id,
  name,
  status: 'active' as const,
  projects,
  layout: { ...EMPTY_LAYOUT },
})

async function flush() {
  for (let i = 0; i < 4; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
  }
}

const sessions = (pinned: boolean) => [
  { id: 's-sox', parent: null, project: 'SOX', pinned },
  { id: 's-pager', parent: null, project: 'Pager', pinned: false },
]

describe('choosing a space while a chat route is open (a068)', () => {
  let host: HTMLDivElement
  let root: ReturnType<typeof createRoot>

  async function mount(pinned: boolean) {
    state.listSessions.mockResolvedValue(sessions(pinned))
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    host = document.body.appendChild(document.createElement('div'))
    root = createRoot(host)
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

  async function openChatInAudit(pinned: boolean) {
    await mount(pinned)
    expect(host.querySelector('[data-panes-session="s-sox"]')).not.toBeNull()
  }

  beforeEach(() => {
    state.session = 's-sox'
    state.navigate.mockReset()
    usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null, previousHref: null })
    useNotices.getState().clear()
    usePanes.setState({
      activeWorkspaceId: 'ws-audit',
      workspaces: [
        { id: MAIN_ID, name: 'Main', status: 'active', layout: { ...EMPTY_LAYOUT } },
        space('ws-audit', 'Audit', ['SOX']),
        space('ws-alerting', 'Alerting', []),
        space('ws-oncall', 'On-call', ['Pager']),
      ],
      leaves: ['s-sox'],
      focused: 's-sox',
    })
  })

  afterEach(async () => {
    await act(async () => root.unmount())
    host.remove()
  })

  const noticeText = () => useNotices.getState().current?.text ?? null
  const record = (id: string) => usePanes.getState().workspaces.find((w) => w.id === id)

  it.each([false, true])('popover pick of an empty space lands there, no bounce notice (pinned=%s)', async (pinned) => {
    await openChatInAudit(pinned)

    // WorkspaceSwitcher.switchTo: switch the space, then navigate to its workspace view.
    await act(async () => {
      switchSpace('ws-alerting')
      navigateToWorkspace(state.navigate, record('ws-alerting'))
    })
    await flush()

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
    expect(noticeText()).toBeNull()
    expect(usePeek.getState().previousSpaceId).toBeNull()
    expect(state.navigate).toHaveBeenCalledWith({ to: '/workspace' })
    // Alerting's empty state: none of the old chat's panes.
    expect(host.querySelector('[data-panes-session="s-sox"]')).toBeNull()
  })

  it.each([false, true])('⌘N pick of an empty space lands there, no bounce notice (pinned=%s)', async (pinned) => {
    await openChatInAudit(pinned)

    // `theuth:switch-workspace`: ⌘3 is Alerting (Main, Audit, Alerting, On-call ⇒ index 2).
    await act(async () => {
      navigateToWorkspace(state.navigate, switchSpaceByIndex(2))
    })
    await flush()

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
    expect(noticeText()).toBeNull()
    expect(usePeek.getState().previousSpaceId).toBeNull()
    expect(state.navigate).toHaveBeenCalledWith({ to: '/workspace' })
    expect(host.querySelector('[data-panes-session="s-sox"]')).toBeNull()
  })

  it('a pick of another space that does not hold the open pinned chat also stays put', async () => {
    await openChatInAudit(true)
    await act(async () => {
      switchSpace('ws-oncall')
      navigateToWorkspace(state.navigate, record('ws-oncall'))
    })
    await flush()
    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(noticeText()).toBeNull()
  })

  it("following a link into another space's chat still switches with the Back notice and the old route does not undo it", async () => {
    await openChatInAudit(true)

    await act(async () => {
      openAcrossLenses(
        { kind: 'session', id: 's-pager', project: 'Pager' },
        { navigate: (href) => void state.navigate({ href }) },
      )
    })
    await flush()

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(noticeText()).toBe('Switched to On-call · ← Back to Audit')
    expect(state.navigate).toHaveBeenCalledWith({ href: '/c/s-pager' })
  })

  it('landing on a chat of another space (deep link) switches with the Back notice', async () => {
    state.session = 's-pager'
    await mount(false)

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(noticeText()).toBe('Switched to On-call · ← Back to Audit')
  })

  describe('Back after a deep-link switch (the route re-landed in the new space)', () => {
    // Empty Alerting is active, no chat open; a deep link to On-call's chat auto-switches with the Back notice.
    async function deepLinkFromEmptyAlerting() {
      usePanes.setState({ activeWorkspaceId: 'ws-alerting', leaves: [], focused: null })
      state.session = 's-pager'
      await mount(false)
      expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
      expect(noticeText()).toBe('Switched to On-call · ← Back to Alerting')
      const back = useNotices.getState().current!.action!
      useNotices.getState().clear()
      state.navigate.mockClear()
      return back
    }

    const expectStayed = () => {
      expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
      expect(noticeText()).toBeNull()
      expect(state.navigate).not.toHaveBeenCalledWith({ href: '/c/s-pager' })
    }

    it('popover pick of the space the link came from stays there', async () => {
      await deepLinkFromEmptyAlerting()
      await act(async () => {
        switchSpace('ws-alerting')
        navigateToWorkspace(state.navigate, record('ws-alerting'))
      })
      await flush()
      expectStayed()
    })

    it('⌘N pick of the space the link came from stays there', async () => {
      await deepLinkFromEmptyAlerting()
      await act(async () => {
        navigateToWorkspace(state.navigate, switchSpaceByIndex(2))
      })
      await flush()
      expectStayed()
    })

    it("the notice's ← Back button stays on the space the link came from", async () => {
      const back = await deepLinkFromEmptyAlerting()
      expect(back.label).toBe('← Back to Alerting')
      await act(async () => back.onClick())
      await flush()
      expectStayed()
    })
  })
})
