import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import type * as Discovery from '@/rpc/discovery'
import type * as RailModule from './Rail'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ComponentProps, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { LayoutNode, WorkspaceHandle } from '@danfessler/trellis'
import { SidebarProvider } from '@/components/ui/sidebar'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { canPopout, openPopout } from '@/lib/popout'
import { tileId } from '@/lib/tiles'
import { AppSidebar } from './AppSidebar'
import { SessionItem } from './SessionItem'

const navigate = vi.fn()
const select = vi.fn()
const mockEnv = vi.hoisted(() => ({ pathname: '/c/chat-1' }))

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  useRouterState: ({ select: s }: { select(st: { location: { href: string; pathname: string } }): unknown }) =>
    s({ location: { href: mockEnv.pathname, pathname: mockEnv.pathname } }),
  Link: ({ to, params = {}, ...props }: ComponentProps<'a'> & { to: string; params?: Record<string, string>; preload?: string }) =>
    h('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/lib/notify', () => ({ notify: { error: vi.fn() } }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/meeting-link', () => ({ useMeetingForSession: () => null, openMeeting: vi.fn() }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: vi.fn(() => true), openPopout: vi.fn(async () => {}) }))
vi.mock('@/components/notes/create', () => ({ createNote: vi.fn() }))
vi.mock('@/components/tasks/TaskModal', () => ({ openNewTaskModal: vi.fn() }))
vi.mock('@/rpc/discovery', async (original) => ({ ...(await original<typeof Discovery>()), supports: () => true }))
vi.mock('@/rpc/capabilities', () => ({
  Capability: ({ children }: { children: ReactNode }) => children,
  useQuerySupport: () => false,
}))
vi.mock('@/components/link/EngineSwitcher', () => ({ EngineSwitcher: () => null }))
vi.mock('@/components/hud/AttentionBadge', () => ({ AttentionBadge: () => null }))
vi.mock('@/components/chat/BroadcastDialog', () => ({ BroadcastDialog: () => null, openBroadcastDialog: vi.fn() }))
vi.mock('@/components/chat/NewChatPane', () => ({ NewChatOnMenu: () => null, machineRows: () => [], openNewChat: vi.fn() }))
vi.mock('@/components/tasks/queries', async (original) => ({ ...(await original<object>()), useMesh: () => ({ data: undefined }) }))
vi.mock('./SearchTrigger', () => ({ SearchTrigger: () => null }))
vi.mock('./Desks', () => ({ Desks: () => null }))
vi.mock('./Rail', async (original) => ({ ...(await original<typeof RailModule>()), RailSections: () => null }))
vi.mock('./SessionList', () => ({
  SessionList: () =>
    h(
      'div',
      { 'data-test-sessions': '' },
      h(SessionItem, {
        id: 'chat-1',
        title: 'First chat',
        created: '2026-12-15T12:00:00Z',
        tags: [],
        pinned: false,
        archived: false,
        project: null,
        owner: '',
        epoch: 1,
        here: true,
        running: false,
        endless: false,
        subagents: undefined,
        active: true,
        selected: false,
        selecting: false,
        select,
      }),
      h(SessionItem, {
        id: 'chat-2',
        title: 'Second chat',
        created: '2026-12-15T12:05:00Z',
        tags: [],
        pinned: false,
        archived: false,
        project: null,
        owner: '',
        epoch: 1,
        here: true,
        running: false,
        endless: false,
        subagents: undefined,
        active: false,
        selected: false,
        selecting: false,
        select,
      }),
    ),
}))

const shape = (ws: WorkspaceHandle, n: LayoutNode | null | undefined = ws.getDocument().root): string => {
  if (!n) return ''
  if (n.kind === 'panel') return n.views.length < 2 ? n.views.join('') : n.views.map((v) => (v === n.selected ? `${v}*` : v)).join('|')
  if (n.kind === 'stage') return shape(ws, n.child)
  return `${n.axis}(${n.children.map((c) => shape(ws, c)).join(', ')})`
}

let unmount = async () => {}
let qc: QueryClient

async function mountSidebar() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  qc = new QueryClient()
  await act(async () => {
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(SidebarProvider, { rail: true, defaultOpen: true }, h(AppSidebar, { session: 'chat-1' })),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
}

beforeEach(() => {
  untile()
  vi.clearAllMocks()
  vi.mocked(canPopout).mockReturnValue(true)
  mockEnv.pathname = '/c/chat-1'
})

afterEach(async () => {
  await unmount()
  untile()
  qc?.clear()
  document.body.innerHTML = ''
})

const clickLink = async (el: Element): Promise<boolean> => {
  let prevented = false
  const sink = (e: Event) => {
    prevented = e.defaultPrevented
    e.preventDefault()
  }
  document.addEventListener('click', sink)
  try {
    await act(async () => {
      el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }))
    })
  } finally {
    document.removeEventListener('click', sink)
  }
  return prevented
}

test('sidebar chat pick adds a new tab in the active pane instead of replacing, and re-picking focuses without duplicating', async () => {
  const ws = tiling(['chat-1'])
  usePanes.getState().select('chat-1')
  await mountSidebar()

  const chat2Link = document.querySelector<HTMLAnchorElement>('a[href="/c/chat-2"]')!
  await clickLink(chat2Link)
  expect(shape(ws)).toBe('chat-1|chat-2*')
  expect(usePanes.getState()).toMatchObject({ focused: 'chat-2', selected: 'chat-2' })

  // Picking chat-1 again focuses chat-1 without duplicating it.
  const chat1Link = document.querySelector<HTMLAnchorElement>('a[href="/c/chat-1"]')!
  await clickLink(chat1Link)
  expect(shape(ws)).toBe('chat-1*|chat-2')
  expect(usePanes.getState().leaves).toEqual(['chat-1', 'chat-2'])
  expect(usePanes.getState()).toMatchObject({ focused: 'chat-1', selected: 'chat-1' })
})

test('sidebar view picks (Agents, Projects/Tasks) add new tabs in the active pane, deduplicate on re-pick, and keep open-in-new-pane & open-in-new-window working', async () => {
  const ws = tiling(['chat-1'])
  usePanes.getState().select('chat-1')
  await mountSidebar()

  const agentsLink = document.querySelector<HTMLAnchorElement>('[data-tour="nav-agents"] a')!
  const projectsLink = document.querySelector<HTMLAnchorElement>('[data-tour="nav-projects"] a')!

  // Clicking Agents adds a new tab in chat-1's panel (and prevents full-page route replacement).
  expect(await clickLink(agentsLink)).toBe(true)
  const agentsLeaf = tileLeaf(tileId('view', '', '/agents'))
  expect(shape(ws)).toBe(`chat-1|${agentsLeaf}*`)

  // Clicking Projects/Tasks adds another tab in the same active panel.
  expect(await clickLink(projectsLink)).toBe(true)
  const projectsPath = projectsLink.getAttribute('href')!
  const projectsLeaf = tileLeaf(tileId('view', '', projectsPath))
  expect(shape(ws)).toBe(`chat-1|${agentsLeaf}|${projectsLeaf}*`)

  // Re-clicking Agents focuses the existing Agents tab without duplicating.
  expect(await clickLink(agentsLink)).toBe(true)
  expect(shape(ws)).toBe(`chat-1|${agentsLeaf}*|${projectsLeaf}`)
  expect(usePanes.getState().leaves).toHaveLength(3)

  // Open-in-new-pane button on Vault still splits beside into a separate panel.
  const vaultPaneBtn = document.querySelector<HTMLButtonElement>('button[aria-label="Open Vault in new pane"]')!
  await act(async () => vaultPaneBtn.click())
  const vaultLeaf = tileLeaf(tileId('view', '', '/secrets'))
  expect(ws.view(vaultLeaf)!.panelId).not.toBe(ws.view('chat-1')!.panelId)

  // Open-in-new-window button on Inbox still opens a pop-out window.
  const inboxWinBtn = document.querySelector<HTMLButtonElement>('button[aria-label="Open Inbox in new window"]')!
  await act(async () => inboxWinBtn.click())
  expect(openPopout).toHaveBeenCalledWith({ kind: 'page', path: '/attention' })
})

test('when no pane is open, sidebar picks fall back to normal route navigation (old behaviour)', async () => {
  untile()
  await mountSidebar()

  const agentsLink = document.querySelector<HTMLAnchorElement>('[data-tour="nav-agents"] a')!
  const chat2Link = document.querySelector<HTMLAnchorElement>('a[href="/c/chat-2"]')!

  // Neither Agents nor chat-2 prevents link navigation or mutates panes when no pane is open.
  expect(await clickLink(agentsLink)).toBe(false)
  expect(await clickLink(chat2Link)).toBe(false)
  expect(usePanes.getState().leaves).toEqual([])
})
