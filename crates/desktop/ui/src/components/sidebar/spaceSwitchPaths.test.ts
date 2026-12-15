// Every way to change the Space ends with the chosen Space active AND the router on that Space's target, over a real
// memory router and the real `/c/$session` route (the one that used to bounce a stale route back). A remount at the
// resulting URL (a reload) then shows the chosen Space with no notice.
// The components' own `useNavigate` is inert here (`nav.inert`): the picker, ⌘N, swipe, create and banner must not need
// it, since the switch itself moves the view through the router registered at the root. One test leaves it live to
// check that the real `WorkspaceHost` is what registers that router.
import '../settings/test-dom'
import { act, createElement as h, type ReactElement } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { SidebarMenu } from '@/components/ui/sidebar'
import { usePeek } from '@/lib/cross-space'
import { deleteSpace, useSpacesUi } from '@/lib/lens'
import { usePanes } from '@/lib/panes'
import { type Mounted, mountRoutes, seedSpaces, sessionList, settle } from '@/routes/-space-switch-harness'
import { useNotices } from '@/store/notices'
import { WorkspaceChip } from '../status/WorkspaceChip'
import { WorkspaceHost } from './WorkspaceSwitcher'
import { WorkspaceRail, WorkspaceRow } from './Workspaces'

const state = vi.hoisted(() => ({ listSessions: vi.fn() }))
const nav = vi.hoisted(() => ({ inert: true, go: () => Promise.resolve() }))

// The components' navigate is inert unless a test leaves it live.
vi.mock('@tanstack/react-router', async (original) => {
  const real = await original<typeof import('@tanstack/react-router')>()
  return {
    ...real,
    useNavigate: () => {
      const go = real.useNavigate()
      return nav.inert ? nav.go : go
    },
  }
})
vi.mock('@/lib/panes', async (original) => ({ ...(await original<object>()), useRoutedPane: () => undefined }))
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

const pointer = (type: string, init: { clientX: number; clientY: number }, pointerType = 'touch') =>
  Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true, ...init }), { pointerId: 1, pointerType })

describe('every menu path switches the Space and moves the view in one action', () => {
  let app: Mounted

  /** App at `/c/s-sox` in Audit, with `chrome` beside the outlet and the real WorkspaceHost mounted. */
  async function open(chrome: ReactElement | null, sidebarOpen = true) {
    state.listSessions.mockResolvedValue(sessionList(true))
    app = await mountRoutes('/c/s-sox', {
      chrome: h('div', null, h(WorkspaceHost), chrome),
      registerNavigate: nav.inert,
      sidebarOpen,
    })
    expect(usePanes.getState().activeWorkspaceId).toBe('ws-audit')
    expect(app.host.querySelector('[data-panes-session="s-sox"]')).not.toBeNull()
  }

  /** The chosen Space is active, the router is on its target, nothing bounced; and a reload shows the same. */
  async function expectLanded(space: string, at: string) {
    await settle(app.router)
    expect(usePanes.getState().activeWorkspaceId).toBe(space)
    expect(app.at()).toBe(at)
    expect(useNotices.getState().current).toBeNull()
    expect(usePeek.getState().previousSpaceId).toBeNull()
    app = await app.remount()
    expect(usePanes.getState().activeWorkspaceId).toBe(space)
    expect(app.at()).toBe(at)
    expect(useNotices.getState().current).toBeNull()
  }

  beforeEach(() => {
    nav.inert = true
    state.listSessions.mockReset()
    usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null })
    useNotices.getState().clear()
    useSpacesUi.setState({ remoteArchivedSpace: null })
    seedSpaces('ws-audit')
  })

  afterEach(async () => {
    await app?.unmount()
    document.body.innerHTML = ''
  })

  const click = (el: Element | null) => act(async () => void (el as HTMLElement).click())

  it('expanded sidebar popover (Spaces row): pick of an empty Space', async () => {
    await open(h(SidebarMenu, null, h(WorkspaceRow, { className: 'h-9' })))
    await click(app.host.querySelector('button[aria-label="Spaces"]'))
    await click(document.body.querySelector('[data-rail-workspace="ws-alerting"]'))
    await expectLanded('ws-alerting', '/workspace')
  })

  it("collapsed rail popover: pick of a Space with a chat lands on that Space's chat", async () => {
    await open(h(WorkspaceRail, { itemClass: 'size-9', wrap: (trigger: ReactElement) => trigger }), false)
    const rail = app.host.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
    await act(async () => {
      rail.dispatchEvent(pointer('pointerover', { clientX: 0, clientY: 0 }, 'mouse'))
      rail.dispatchEvent(pointer('pointerenter', { clientX: 0, clientY: 0 }, 'mouse'))
    })
    await click(document.body.querySelector('[data-slot="popover-content"] [data-rail-workspace="ws-oncall"]'))
    await expectLanded('ws-oncall', '/c/s-pager')
  })

  it('⌘3 (theuth:switch-workspace by index): the mounted WorkspaceHost registers the router that moves the view', async () => {
    nav.inert = false
    await open(null)
    await act(async () => {
      window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: 2 } }))
    })
    await expectLanded('ws-alerting', '/workspace')
  })

  it("⌘1 (Main) lands on Main's own chat", async () => {
    await open(null)
    await act(async () => {
      window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: 0 } }))
    })
    await expectLanded('main', '/c/s-home')
  })

  it('the ⌘` switcher palette: Enter on a filtered Space', async () => {
    await open(null)
    await act(async () => {
      window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
    })
    const input = document.querySelector<HTMLInputElement>('input[aria-label="Filter spaces"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'on-')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
    })
    await expectLanded('ws-oncall', '/c/s-pager')
  })

  it('status-bar chip popover: pick of an empty Space', async () => {
    await open(h(WorkspaceChip))
    await click(app.host.querySelector('[data-workspace-chip]'))
    const items = [...document.querySelectorAll<HTMLButtonElement>('[data-workspace-chip-item]')]
    await click(items.find((i) => i.textContent?.includes('Alerting')) ?? null)
    await expectLanded('ws-alerting', '/workspace')
  })

  it('status-bar chip swipe steps to the next Space', async () => {
    await open(h(WorkspaceChip))
    const chip = app.host.querySelector<HTMLButtonElement>('[data-workspace-chip]')!
    await act(async () => {
      chip.dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20 }))
      chip.dispatchEvent(pointer('pointermove', { clientX: 80, clientY: 22 }))
      chip.dispatchEvent(pointer('pointerup', { clientX: 80, clientY: 22 }))
    })
    // Main, Audit, Alerting, On-call: the step after Audit is Alerting.
    await expectLanded('ws-alerting', '/workspace')
  })

  it('creating a Space lands on its empty state', async () => {
    await open(null)
    await act(async () => {
      window.dispatchEvent(new CustomEvent('theuth:new-workspace'))
    })
    const form = document.querySelector<HTMLInputElement>('#new-workspace-name')!.closest('form')!
    await act(async () => {
      form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    })
    await vi.waitFor(() => expect(usePanes.getState().workspaces).toHaveLength(5))
    await expectLanded(usePanes.getState().workspaces[4]!.id, '/workspace')
  })

  it("the archived banner's Switch to Main lands on Main's chat", async () => {
    await open(null)
    await act(async () => useSpacesUi.getState().setRemoteArchivedSpace({ id: 'ws-audit', name: 'Audit' }))
    const button = [...document.querySelectorAll('[data-space-archived-banner] button')].find((b) => b.textContent?.includes('Switch to Main'))
    await click(button ?? null)
    await expectLanded('main', '/c/s-home')
    expect(useSpacesUi.getState().remoteArchivedSpace).toBeNull()
  })

  it("deleting the active Space falls back to the Space before it (Main) and lands on its chat", async () => {
    await open(null)
    await act(async () => void deleteSpace('ws-audit'))
    await expectLanded('main', '/c/s-home')
  })
})
