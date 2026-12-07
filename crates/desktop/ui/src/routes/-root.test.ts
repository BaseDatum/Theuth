// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
import '../components/settings/test-dom'
import { act, createElement as h, type ComponentType, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { expect, test, vi } from 'vitest'
import { Route } from './__root'

const env = vi.hoisted(() => ({
  pathname: '/costs',
  suspend: null as Promise<void> | null,
  throwErr: null as Error | null,
}))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  createRootRoute: (options: { component: ComponentType }) => ({ options }),
  Outlet: () => {
    if (env.throwErr) throw env.throwErr
    if (env.suspend) throw env.suspend
    return h('main', { 'data-outlet': env.pathname })
  },
  useRouterState: ({ select }: { select(s: { location: { pathname: string } }): unknown }) => select({ location: { pathname: env.pathname } }),
  useNavigate: () => vi.fn(),
  useParams: () => ({}),
}))
// The shell's own pieces: a page window must render none of them (and their module graphs need a real browser).
vi.mock('@/components/chat/NewChatPane', () => ({ openNewChat: vi.fn() }))
vi.mock('@/components/chat/Panes', () => ({ DragOverlay: () => h('div', { 'data-drag': true }) }))
vi.mock('@/components/chat/slash', () => ({ settings: vi.fn() }))
vi.mock('@/components/routines/RoutineChat', () => ({ RoutineDraftBridge: () => null }))
vi.mock('@/components/autoresearch/SetupPane', () => ({ StudyDraftBridge: () => null }))
vi.mock('@/lib/costs/queries', () => ({ CostsPrefetch: () => h('i', { 'data-prefetch': true }) }))
vi.mock('@/rpc/capabilities', () => ({ Capability: ({ children }: { children: ReactNode }) => children }))
vi.mock('@/lib/hotkeys', () => ({ useHotkeys: vi.fn(), isMacDesktop: () => false }))
vi.mock('@/lib/popout', async (original) => ({
  ...(await original<object>()),
  POPOUT: { kind: 'page', path: '/costs' },
  isPopout: () => true,
  closePopout: vi.fn(),
}))
// `onMenuCloseTile` is the popped root's ⌥⌘W hook (`closePopoutOnMenuCloseTile`): the real one returns Promise<unlisten>.
const menuClose = vi.hoisted(() => ({ cb: null as (() => void) | null, unlisten: vi.fn() }))
vi.mock('@/lib/tauri', () => ({
  isIsland: () => false,
  isOverlay: () => false,
  onMenuCloseTile: (cb: () => void) => {
    menuClose.cb = cb
    return Promise.resolve(menuClose.unlisten)
  },
}))
vi.mock('@/components/sidebar/AppSidebar', () => ({ AppSidebar: () => h('nav', { 'data-rail': true }) }))
vi.mock('@/components/sidebar/SearchDialog', () => ({ SearchDialog: () => h('div', { 'data-search': true }) }))
vi.mock('@/components/meeting/MeetingBar', () => ({ MeetingBar: () => h('div', { 'data-meeting-bar': true }) }))
vi.mock('@/components/costs/Resident', () => ({ CostsResident: () => h('div', { 'data-resident': true }), ResidentCtx: {} }))
vi.mock('@/components/tasks/queries', () => ({ useLiveTasks: vi.fn() }))
vi.mock('@/components/tasks/TaskModal', () => ({ NewTaskHost: () => null }))

test('a page window renders its route alone — no rail, search, meeting bar or resident costs host — loads its own cube and titles itself', async () => {
  const Shell = Route.options.component!
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  menuClose.cb = null
  menuClose.unlisten.mockClear()
  await act(async () => root.render(h(Shell)))
  expect(host.querySelector('[data-outlet="/costs"]')).not.toBeNull()
  // ⌥⌘W closes the popped window: the hook is registered while it is mounted ...
  expect(menuClose.cb).toBeTypeOf('function')
  expect(menuClose.unlisten).not.toHaveBeenCalled()
  for (const shell of ['data-rail', 'data-search', 'data-drag', 'data-meeting-bar', 'data-resident']) expect(host.querySelector(`[${shell}]`)).toBeNull()
  // Its own query cache: without the cube bridge the popped Costs page would stay empty.
  expect(host.querySelector('[data-prefetch]')).not.toBeNull()
  expect(document.title).toBe('Costs')
  // Another page of the same window retitles it.
  env.pathname = '/attention'
  await act(async () => root.render(h(Shell, { key: 'next' })))
  expect(host.querySelector('[data-outlet="/attention"]')).not.toBeNull()
  expect(document.title).toBe('Inbox')
  await act(async () => root.unmount())
  // ... and released when it unmounts (the unlisten is behind the registration's promise).
  await vi.waitFor(() => expect(menuClose.unlisten).toHaveBeenCalledTimes(2)) // the key change remounted it once before
  host.remove()
})

test('Popped root shows startup-style loading card while route suspends and error card with Retry if route fails', async () => {
  const Shell = Route.options.component!
  let resolveRoute!: () => void
  env.pathname = '/costs'
  env.suspend = new Promise<void>((r) => {
    resolveRoute = () => {
      env.suspend = null
      r()
    }
  })

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(Shell)))
  expect(host.querySelector('[data-popout-loading]')).not.toBeNull()
  expect(host.textContent).toContain('Opening Costs')
  expect(host.textContent).toContain('Connected to theuth')
  expect(host.textContent).toContain('Loading Costs…')

  await act(async () => {
    resolveRoute()
  })
  expect(host.querySelector('[data-popout-loading]')).toBeNull()
  expect(host.querySelector('[data-outlet="/costs"]')).not.toBeNull()

  vi.spyOn(console, 'error').mockImplementation(() => {})
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  env.throwErr = new Error('chunk failed')
  await act(async () => root.render(h(Shell, { key: 'err' })))
  expect(host.textContent).toContain('Could not open Costs')
  expect(host.textContent).toContain('chunk failed')

  env.throwErr = null
  const retryBtn = [...host.querySelectorAll('button')].find((b) => b.textContent === 'Retry')
  expect(retryBtn).toBeDefined()
  await act(async () => retryBtn!.click())
  expect(host.querySelector('[data-outlet="/costs"]')).not.toBeNull()

  await act(async () => root.unmount())
  host.remove()
  vi.restoreAllMocks()
})
