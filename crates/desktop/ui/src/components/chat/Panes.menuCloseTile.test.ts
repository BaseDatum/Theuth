import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { hydrateWorkspaces, STORAGE_KEY, tileLeaf, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { untile } from '@/lib/panes.testing'
import { openTile, tileId } from '@/lib/tiles'
import { Panes } from './Panes'

// The seam `lib/tauri.ts` listens through: the native menu's `menu:close-tile` reaches the webview as a Tauri event.
const { listeners, unlistened } = vi.hoisted(() => ({
  listeners: new Map<string, (e: { payload: unknown }) => void>(),
  unlistened: [] as string[],
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }))
vi.mock('@tauri-apps/api/event', () => ({
  emitTo: vi.fn(),
  listen: vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
    listeners.set(event, cb)
    return () => {
      unlistened.push(event)
      listeners.delete(event)
    }
  }),
}))
vi.mock('@tauri-apps/api/window', () => ({ Window: class {}, getCurrentWindow: () => ({ label: 'main' }) }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn() }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))
vi.mock('@/lib/hotkeys', async (original) => ({ ...(await original<object>()), isMacDesktop: () => true }))

beforeEach(() => {
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  listeners.clear()
  unlistened.length = 0
  Object.assign(window, { __TAURI_INTERNALS__: {} })
})
afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  document.body.innerHTML = ''
})

test('the mounted Panes listens for menu:close-tile and closes the focused tile; unmounting unregisters the listener', async () => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const render = (id: string) => h('div', { 'data-body': id }, id)
  await act(async () =>
    root.render(h(QueryClientProvider, { client: new QueryClient() }, h(SidebarProvider, null, h(Panes, { session: 'a', kinds: ['jobs'], render })))),
  )
  expect(listeners.has('menu:close-tile')).toBe(true)

  const jobs = tileLeaf(tileId('jobs', 'a'))
  await act(async () => void openTile({ kind: 'jobs', host: 'a', props: {} }))
  expect(usePanes.getState().leaves).toEqual(['a', jobs])
  await act(async () => usePanes.getState().ws!.focus(jobs))

  await act(async () => listeners.get('menu:close-tile')!({ payload: null }))
  expect(usePanes.getState().leaves).toEqual(['a'])

  await act(async () => root.unmount())
  expect(unlistened).toEqual(['menu:close-tile'])
  expect(listeners.has('menu:close-tile')).toBe(false)
})
