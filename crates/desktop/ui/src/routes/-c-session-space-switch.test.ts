// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
// Switching the Space and moving the view are one action. Real memory router over the real `/c/$session` and
// `/workspace` routes, real panes store, real lens hooks and real `openAcrossLenses`: only the RPC and the pane
// renderer are stubbed. Choosing a Space lands on that Space's target and never reads as a followed link (a068);
// only a link or deep link into another Space's chat auto-switches, with the "Switched to … · ← Back to …" notice.
import '../components/settings/test-dom'
import { act, createElement as h } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { openAcrossLenses, usePeek } from '@/lib/cross-space'
import { archiveSpace, MAIN_ID, switchSpace, switchSpaceByIndex } from '@/lib/lens'
import { usePanes } from '@/lib/panes'
import { useNotices } from '@/store/notices'
import { type Mounted, mountRoutes, seedSpaces, sessionList, settle } from './-space-switch-harness'

const state = vi.hoisted(() => ({ listSessions: vi.fn() }))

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

describe('switching a Space moves the view with it (a068)', () => {
  let app: Mounted | null = null

  async function open(entry: string, pinned = false) {
    state.listSessions.mockResolvedValue(sessionList(pinned))
    app = await mountRoutes(entry)
    return app
  }

  /** What a reload does: the whole app mounts again at the URL the switch left behind. */
  async function reload() {
    const href = app!.at()
    await app!.unmount()
    app = await mountRoutes(href)
    return app
  }

  beforeEach(() => {
    state.listSessions.mockReset()
    usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null })
    useNotices.getState().clear()
    seedSpaces('ws-audit')
  })

  afterEach(async () => {
    await app?.unmount()
    app = null
  })

  const noticeText = () => useNotices.getState().current?.text ?? null
  const pane = (a: Mounted) => a.host.querySelector('[data-panes-session]')?.getAttribute('data-panes-session') ?? null

  it.each([false, true])('picking an empty Space leaves the chat route for /workspace, no bounce notice (pinned=%s)', async (pinned) => {
    const a = await open('/c/s-sox', pinned)
    expect(pane(a)).toBe('s-sox')

    await act(async () => switchSpace('ws-alerting'))
    await settle(a.router)

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
    expect(a.at()).toBe('/workspace')
    expect(noticeText()).toBeNull()
    expect(usePeek.getState().previousSpaceId).toBeNull()
    expect(pane(a)).toBe('none')

    // A reload at that URL shows the same Space, still no notice.
    const again = await reload()
    expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
    expect(again.at()).toBe('/workspace')
    expect(noticeText()).toBeNull()
  })

  it.each([false, true])('⌘3 (switch by index) lands on the Space, no bounce notice (pinned=%s)', async (pinned) => {
    const a = await open('/c/s-sox', pinned)

    // Main, Audit, Alerting, On-call ⇒ index 2 is Alerting.
    await act(async () => void switchSpaceByIndex(2))
    await settle(a.router)

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
    expect(a.at()).toBe('/workspace')
    expect(noticeText()).toBeNull()
    expect(pane(a)).toBe('none')
  })

  it("picking a Space that holds another chat lands on that Space's chat", async () => {
    const a = await open('/c/s-sox', true)

    await act(async () => switchSpace('ws-oncall'))
    await settle(a.router)

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(a.at()).toBe('/c/s-pager')
    expect(noticeText()).toBeNull()
    expect(pane(a)).toBe('s-pager')

    const again = await reload()
    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(again.at()).toBe('/c/s-pager')
    expect(noticeText()).toBeNull()
  })

  it("a Space with a saved full-screen route is entered at that route; re-entering the active Space with ignoreRoute is not", async () => {
    usePanes.setState({
      workspaces: usePanes.getState().workspaces.map((w) => (w.id === 'ws-oncall' ? { ...w, route: '/tasks' } : w)),
    })
    const a = await open('/c/s-sox')

    await act(async () => switchSpace('ws-oncall'))
    await settle(a.router)
    expect(a.at()).toBe('/tasks')
    expect(noticeText()).toBeNull()

    await act(async () => switchSpace('ws-oncall', { ignoreRoute: true }))
    await settle(a.router)
    expect(a.at()).toBe('/c/s-pager')
  })

  it('archiving the active Space falls back to Main and lands on its target', async () => {
    const a = await open('/c/s-sox')

    await act(async () => void archiveSpace('ws-audit'))
    await settle(a.router)

    expect(usePanes.getState().activeWorkspaceId).toBe(MAIN_ID)
    expect(a.at()).toBe('/c/s-home')
    expect(noticeText()).toBeNull()

    await reload()
    expect(usePanes.getState().activeWorkspaceId).toBe(MAIN_ID)
    expect(noticeText()).toBeNull()
  })

  it("following a link into another Space's chat still switches with the Back notice, and the route being left does not undo it", async () => {
    const a = await open('/c/s-sox', true)

    await act(async () => {
      openAcrossLenses(
        { kind: 'session', id: 's-pager', project: 'Pager' },
        { navigate: (href) => a.router.navigate({ href }) },
      )
    })
    await settle(a.router)

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(a.at()).toBe('/c/s-pager')
    expect(noticeText()).toBe('Switched to On-call · ← Back to Audit')
  })

  it('landing on a chat of another Space (deep link) switches with the Back notice', async () => {
    const a = await open('/c/s-pager')

    expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
    expect(a.at()).toBe('/c/s-pager')
    expect(noticeText()).toBe('Switched to On-call · ← Back to Audit')
  })

  describe('Back after a switch by link', () => {
    // Empty Alerting is active, no chat open; a deep link to On-call's chat auto-switches with the Back notice.
    async function deepLinkFromEmptyAlerting() {
      seedSpaces('ws-alerting')
      const a = await open('/c/s-pager')
      expect(usePanes.getState().activeWorkspaceId).toBe('ws-oncall')
      expect(noticeText()).toBe('Switched to On-call · ← Back to Alerting')
      const back = useNotices.getState().current!.action!
      useNotices.getState().clear()
      return { a, back }
    }

    it('picking the Space the link came from lands there and stays', async () => {
      const { a } = await deepLinkFromEmptyAlerting()
      await act(async () => switchSpace('ws-alerting'))
      await settle(a.router)
      expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
      expect(a.at()).toBe('/workspace')
      expect(noticeText()).toBeNull()
    })

    it('⌘3 to the Space the link came from lands there and stays', async () => {
      const { a } = await deepLinkFromEmptyAlerting()
      await act(async () => void switchSpaceByIndex(2))
      await settle(a.router)
      expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
      expect(a.at()).toBe('/workspace')
      expect(noticeText()).toBeNull()
    })

    it("the notice's ← Back button lands on the Space the link came from", async () => {
      const { a, back } = await deepLinkFromEmptyAlerting()
      expect(back.label).toBe('← Back to Alerting')
      await act(async () => back.onClick())
      await settle(a.router)
      expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
      expect(a.at()).toBe('/workspace')
      expect(noticeText()).toBeNull()
    })

    it("← Back after a followed link returns to the previous Space's own chat", async () => {
      const a = await open('/c/s-sox', true)
      await act(async () => {
        openAcrossLenses(
          { kind: 'session', id: 's-pager', project: 'Pager' },
          { navigate: (href) => a.router.navigate({ href }) },
        )
      })
      await settle(a.router)
      const back = useNotices.getState().current!.action!
      useNotices.getState().clear()

      await act(async () => back.onClick())
      await settle(a.router)

      expect(usePanes.getState().activeWorkspaceId).toBe('ws-audit')
      expect(a.at()).toBe('/c/s-sox')
      expect(noticeText()).toBeNull()
    })
  })
})
