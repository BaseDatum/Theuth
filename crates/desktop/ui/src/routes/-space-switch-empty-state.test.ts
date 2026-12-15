// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
// The real router, the real `/c/$session` and `/workspace` routes and the REAL Panes (a Trellis workspace): choosing an
// empty Space shows its empty state, with the pane of the chat that was open in the Space before gone.
import '../components/settings/test-dom'
import { act } from 'react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { switchSpace } from '@/lib/lens'
import { hydrateWorkspaces, STORAGE_KEY, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { useNotices } from '@/store/notices'
import { type Mounted, mountRoutes, seedSpaces, sessionList, settle } from './-space-switch-harness'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({ list_sessions: async () => sessionList(), load_session: () => Promise.reject(new Error('unused')) }),
}))
vi.mock('@/rpc/capabilities', async (original) => ({
  ...(await original<object>()),
  useQuerySupport: (methods: string[]) => methods.every((m) => m === 'list_sessions'),
}))
vi.mock('@/lib/hotkeys', async (original) => ({ ...(await original<object>()), isMacDesktop: () => true }))
vi.mock('@/components/chat/LiveSession', () => ({ LiveSession: () => null, useSessionLoad: vi.fn() }))
vi.mock('@/components/chat/NewChatPane', () => ({ NewChatPane: () => null }))
vi.mock('@/components/chat/SearchSession', () => ({ SearchSession: () => null }))
vi.mock('@/components/chat/WebFrame', () => ({ WebFrame: () => null }))
vi.mock('@/components/tiles/registry', () => ({ TILE_ICONS: {}, TILE_KINDS: {}, TileLeaf: () => null }))

let app: Mounted | null = null

beforeEach(() => {
  // jsdom's `addEventListener` takes only its own `AbortSignal`, which Trellis's `createWorkspace` listens with.
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  for (const key of [STORAGE_KEY, WORKSPACES_STORAGE_KEY, WORKSPACE_LAYOUTS_V2_KEY]) localStorage.removeItem(key)
  hydrateWorkspaces()
  useNotices.getState().clear()
  seedSpaces('ws-audit')
})

afterEach(async () => {
  await app?.unmount()
  app = null
  document.body.innerHTML = ''
  for (const key of [STORAGE_KEY, WORKSPACES_STORAGE_KEY, WORKSPACE_LAYOUTS_V2_KEY]) localStorage.removeItem(key)
})

it('picking an empty Space from an open chat renders its empty state and removes the chat pane', async () => {
  app = await mountRoutes('/c/s-sox')
  await vi.waitFor(() => expect(app!.host.querySelector('[data-pane="s-sox"]')).not.toBeNull())
  expect(app.host.querySelector('[data-empty-workspace]')).toBeNull()

  await act(async () => switchSpace('ws-alerting'))
  await settle(app.router)

  expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
  expect(app.at()).toBe('/workspace')
  expect(app.host.querySelector('[data-empty-workspace]')).not.toBeNull()
  expect(app.host.querySelector('[data-pane="s-sox"]')).toBeNull()
  expect(useNotices.getState().current).toBeNull()

  // A reload at that URL: the same empty Space, no pane of the old chat, no notice.
  app = await app.remount()
  expect(usePanes.getState().activeWorkspaceId).toBe('ws-alerting')
  expect(app.host.querySelector('[data-empty-workspace]')).not.toBeNull()
  expect(app.host.querySelector('[data-pane="s-sox"]')).toBeNull()
  expect(useNotices.getState().current).toBeNull()
})
