import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import type * as Discovery from '@/rpc/discovery'
import type * as RailModule from './Rail'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { openNewChat } from '@/components/chat/NewChatPane'
import { applyOptimisticDeckPin, decksKey } from '@/components/decks/useDeckLive'
import type { DeckSummary } from '@/components/decks/types'
import { openNewTaskModal } from '@/components/tasks/TaskModal'
import { SidebarProvider, useSidebar } from '@/components/ui/sidebar'
import { isDraft, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { registerSpaceNavigate } from '@/lib/space-route'
import { canPopout, openPopout, popoutLabel, type PopoutTarget } from '@/lib/popout'
import { tileId } from '@/lib/tiles'
import { AppSidebar } from './AppSidebar'

const navigate = vi.fn()
const mockEnv = vi.hoisted(() => ({
  pathname: '/c/root',
  supports: ((_required?: unknown) => true) as (required?: unknown) => boolean,
  peers: false,
}))
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  useRouterState: ({ select }: { select(s: { location: { href: string; pathname: string } }): unknown }) => select({ location: { href: mockEnv.pathname, pathname: mockEnv.pathname } }),
  Link: ({ to, params = {}, ...props }: ComponentProps<'a'> & { to: string; params?: Record<string, string>; preload?: string }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/lib/notify', () => ({ notify: { error: vi.fn() } }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: vi.fn(() => true), openPopout: vi.fn(async () => {}) }))
vi.mock('@/components/notes/create', () => ({ createNote: vi.fn() }))
vi.mock('@/components/tasks/TaskModal', () => ({ openNewTaskModal: vi.fn() }))
vi.mock('@/rpc/discovery', async (original) => ({ ...(await original<typeof Discovery>()), supports: (_d: unknown, req?: unknown) => mockEnv.supports(req) }))
vi.mock('@/rpc/capabilities', () => ({
  Capability: ({ required, hide, children }: { required: unknown; hide?: boolean; children: ReactNode }) => (mockEnv.supports(required) ? children : hide ? null : null),
  useQuerySupport: () => false,
}))
vi.mock('@/components/link/EngineSwitcher', () => ({ EngineSwitcher: () => null }))
vi.mock('@/components/hud/AttentionBadge', () => ({ AttentionBadge: () => null }))
vi.mock('@/components/chat/BroadcastDialog', () => ({ BroadcastDialog: () => null, openBroadcastDialog: vi.fn() }))
vi.mock('@/components/chat/NewChatPane', () => ({
  NewChatOnMenu: () => null,
  machineRows: () => (mockEnv.peers ? [{ id: null, name: 'This machine' }] : []),
  openNewChat: vi.fn(),
}))
vi.mock('./SearchTrigger', () => ({ SearchTrigger: () => null }))
vi.mock('./SessionList', () => ({ SessionList: () => null }))
vi.mock('./Desks', () => ({ Desks: () => createElement('li', { 'data-desks-section': '' }) }))
vi.mock('./Rail', async (original) => ({ ...(await original<typeof RailModule>()), RailSections: () => createElement('div', { 'data-rail-sections': '' }) }))

let unmount = async () => {}
let client: QueryClient
async function mount(props: { open?: boolean; seed?: (qc: QueryClient) => void } = {}) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient()
  props.seed?.(client)
  const shell = createElement(SidebarProvider, { rail: true, defaultOpen: props.open ?? true }, createElement(AppSidebar, { session: 'root' }))
  await act(async () => root.render(createElement(QueryClientProvider, { client, children: shell })))
  unmount = async () => { await act(async () => root.unmount()) }
}
beforeEach(() => {
  untile()
  vi.clearAllMocks()
  vi.mocked(canPopout).mockReturnValue(true)
  mockEnv.pathname = '/c/root'
  mockEnv.supports = () => true
  mockEnv.peers = false
})
afterEach(async () => {
  await unmount()
  untile()
  usePanes.setState((s) => ({
    workspaces: s.workspaces.map((w) => ({ ...w, layout: null })),
  }))
  localStorage.clear()
  client?.clear()
  document.body.innerHTML = ''
})

/** The row (menu item) whose text starts with `label`, and its action buttons (null when it has none). */
const row = (label: string) => {
  const item = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].find((el) => el.textContent?.trim().startsWith(label))!
  return {
    item,
    button: item.querySelector<HTMLButtonElement>(`button[aria-label="Open ${label} in new window"]`),
    paneButton: item.querySelector<HTMLButtonElement>(`button[aria-label="Open ${label} in new pane"]`),
  }
}
const click = (el: HTMLElement) => act(async () => el.click())

test('expanded sidebar and collapsed rail follow the exact 9-row order (including Vault between Library and Costs), give Task a plain Hourglass icon, and omit Terminals/Note/Boards/Decks rows', async () => {
  await mount()
  const contentRows = [
    ...document.querySelectorAll<HTMLElement>('[data-sidebar="content"] [data-sidebar="menu-item"]'),
  ].map((el) => {
    const text = el.textContent?.trim() ?? ''
    // Spaces includes the active workspace name hint; Chat includes its shortcut chord suffix.
    if (text.startsWith('Spaces')) return 'Spaces'
    return text.startsWith('Chat') ? 'Chat' : text
  })
  expect(contentRows).toEqual([
    'Inbox',
    'Spaces',
    'Chat',
    'Task',
    'Agents',
    'Projects',
    'Library',
    'Vault',
  ])
  for (const absent of ['Activity', 'Costs', 'Talk', 'Meeting', 'Secrets', 'Whiteboards', 'Terminals', 'Note', 'Boards', 'Decks']) {
    expect(contentRows).not.toContain(absent)
  }
  expect(document.querySelector('[aria-label="Activity"]')).toBeNull()
  expect(document.querySelector('[aria-label="Costs"]')).toBeNull()
  expect(document.querySelector('[data-tour="nav-activity"]')).toBeNull()
  expect(document.querySelector('[data-tour="nav-costs"]')).toBeNull()
  expect(document.querySelector('[aria-label="Terminals"]')).toBeNull()
  expect(document.querySelector('[aria-label="New note"]')).toBeNull()
  expect(document.querySelector('[aria-label="Boards"]')).toBeNull()
  expect(document.querySelector('[aria-label="Decks"]')).toBeNull()
  expect(document.querySelector('[aria-label="Whiteboards"]')).toBeNull()
  expect(document.querySelector('[aria-label="Talk"]')).toBeNull()
  expect(document.querySelector('[aria-label="Meeting"]')).toBeNull()
  expect(document.querySelector('[aria-label="Secrets"]')).toBeNull()
  expect(document.querySelector('a[href="/meetings/new"]')).toBeNull()
  // Inbox row uses Bird icon.
  const inboxRow = row('Inbox').item
  expect(inboxRow.querySelector('.lucide-bird')).not.toBeNull()
  expect(inboxRow.querySelector('.lucide-inbox')).toBeNull()
  // Spaces row uses Eye icon.
  const spacesRow = row('Spaces').item
  expect(spacesRow.querySelector('.lucide-eye')).not.toBeNull()
  expect(spacesRow.querySelector('.lucide-layout-dashboard')).toBeNull()
  // Chat row uses MessageCircle icon.
  const chatRow = row('Chat').item
  expect(chatRow.querySelector('.lucide-message-circle')).not.toBeNull()
  expect(chatRow.querySelector('.lucide-square-pen')).toBeNull()
  // Vault row uses Vault icon, links to /secrets, and carries its tour anchor.
  const vaultRow = row('Vault').item
  expect(vaultRow.getAttribute('data-tour')).toBe('nav-vault')
  expect(vaultRow.querySelector('a')?.getAttribute('href')).toBe('/secrets')
  expect(vaultRow.querySelector('.lucide-vault')).not.toBeNull()
  expect(vaultRow.querySelector('.lucide-lock')).toBeNull()
  // Header broadcast button uses Rss icon; collapse toggle uses direction-aware wall+chevrons; footer Settings uses Settings2.
  const broadcastBtn = document.querySelector<HTMLButtonElement>('button[aria-label="Broadcast…"]')!
  expect(broadcastBtn).not.toBeNull()
  expect(broadcastBtn.querySelector('.lucide-rss')).not.toBeNull()
  expect(broadcastBtn.querySelector('.lucide-megaphone')).toBeNull()
  const collapseBtn = document.querySelector<HTMLButtonElement>('button[aria-label="Collapse sidebar"]')!
  expect(collapseBtn.querySelector('[data-icon="sidebar-toggle"][data-collapsed="false"]')).not.toBeNull()
  expect(collapseBtn.querySelector('path[d="M14 7l-5 5 5 5"]')).not.toBeNull()
  expect(collapseBtn.querySelector('.lucide-panel-left')).toBeNull()
  const settingsRow = row('Settings').item
  expect(settingsRow.querySelector('.lucide-settings-2')).not.toBeNull()
  expect(settingsRow.querySelector('.lucide-settings')).toBeNull()
  // Task row uses Hourglass with no Plus badge and no relative wrapper.
  const taskBtn = row('Task').item.querySelector<HTMLButtonElement>('button[aria-label="New task"]')!
  expect(taskBtn.querySelector('.lucide-hourglass')).not.toBeNull()
  expect(taskBtn.querySelector('.lucide-square-check-big')).toBeNull()
  expect(taskBtn.querySelector('.lucide-plus')).toBeNull()
  expect(taskBtn.querySelector('span.relative')).toBeNull()
  // Agents row uses Feather icon; Projects row uses Pyramid icon.
  const agentsRow = row('Agents').item
  expect(agentsRow.querySelector('.lucide-feather')).not.toBeNull()
  expect(agentsRow.querySelector('.lucide-bot')).toBeNull()
  const projectsRow = row('Projects').item
  expect(projectsRow.querySelector('.lucide-pyramid')).not.toBeNull()
  expect(projectsRow.querySelector('.lucide-folder-kanban')).toBeNull()
  // Library row uses Landmark icon and keeps its tour anchor.
  const libraryRow = row('Library').item
  expect(libraryRow.getAttribute('data-tour')).toBe('nav-library')
  expect(libraryRow.querySelector('.lucide-landmark')).not.toBeNull()
  expect(libraryRow.querySelector('.lucide-library')).toBeNull()

  await unmount()
  await mount({ open: false })
  const navLabels = [
    ...document.querySelectorAll<HTMLElement>('nav[aria-label="Sidebar"] > a[aria-label], nav[aria-label="Sidebar"] > button[aria-label]'),
  ].map((el) => el.getAttribute('aria-label'))
  expect(navLabels).toEqual([
    'Inbox',
    'Spaces',
    'New chat',
    'New task',
    'Agents',
    'Projects',
    'Library',
    'Vault',
  ])
  const railInboxLink = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="Inbox"]')!
  expect(railInboxLink.querySelector('.lucide-bird')).not.toBeNull()
  expect(railInboxLink.querySelector('.lucide-inbox')).toBeNull()
  const railSpacesBtn = document.querySelector<HTMLButtonElement>('nav[aria-label="Sidebar"] > button[aria-label="Spaces"]')!
  expect(railSpacesBtn.querySelector('.lucide-eye')).not.toBeNull()
  expect(railSpacesBtn.querySelector('.lucide-layout-dashboard')).toBeNull()
  const railChatLink = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="New chat"]')!
  expect(railChatLink.querySelector('.lucide-message-circle')).not.toBeNull()
  expect(railChatLink.querySelector('.lucide-square-pen')).toBeNull()
  const railTaskBtn = document.querySelector<HTMLButtonElement>('nav[aria-label="Sidebar"] > button[aria-label="New task"]')!
  expect(railTaskBtn.querySelector('.lucide-hourglass')).not.toBeNull()
  expect(railTaskBtn.querySelector('.lucide-square-check-big')).toBeNull()
  expect(railTaskBtn.querySelector('.lucide-plus')).toBeNull()
  expect(railTaskBtn.querySelector('span.relative')).toBeNull()
  const railAgentsLink = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="Agents"]')!
  expect(railAgentsLink.querySelector('.lucide-feather')).not.toBeNull()
  expect(railAgentsLink.querySelector('.lucide-bot')).toBeNull()
  const railProjectsLink = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="Projects"]')!
  expect(railProjectsLink.querySelector('.lucide-pyramid')).not.toBeNull()
  expect(railProjectsLink.querySelector('.lucide-folder-kanban')).toBeNull()
  const railLibraryBtn = document.querySelector<HTMLButtonElement>('nav[aria-label="Sidebar"] > button[aria-label="Library"]')!
  expect(railLibraryBtn.getAttribute('data-tour')).toBe('nav-library')
  expect(railLibraryBtn.querySelector('.lucide-landmark')).not.toBeNull()
  expect(railLibraryBtn.querySelector('.lucide-library')).toBeNull()
  const railVaultLink = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="Vault"]')!
  expect(railVaultLink).not.toBeNull()
  expect(railVaultLink.getAttribute('href')).toBe('/secrets')
  expect(railVaultLink.getAttribute('data-tour')).toBe('nav-vault')
  expect(railVaultLink.querySelector('.lucide-vault')).not.toBeNull()
  expect(railVaultLink.querySelector('.lucide-lock')).toBeNull()
  expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Activity"]')).toBeNull()
  expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Costs"]')).toBeNull()
  const railBroadcastBtn = document.querySelector<HTMLButtonElement>('[data-sidebar="rail-surface"] button[aria-label="Broadcast…"]')!
  expect(railBroadcastBtn.querySelector('.lucide-rss')).not.toBeNull()
  expect(railBroadcastBtn.querySelector('.lucide-megaphone')).toBeNull()
  const railExpandBtn = document.querySelector<HTMLButtonElement>('[data-sidebar="rail-surface"] button[aria-label="Expand sidebar"]')!
  expect(railExpandBtn.querySelector('[data-icon="sidebar-toggle"][data-collapsed="true"]')).not.toBeNull()
  expect(railExpandBtn.querySelector('path[d="M9 7l5 5-5 5"]')).not.toBeNull()
  expect(railExpandBtn.querySelector('.lucide-panel-left')).toBeNull()
  const railSettingsBtn = document.querySelector<HTMLButtonElement>('[data-sidebar="rail-surface"] button[aria-label="Settings"]')!
  expect(railSettingsBtn.querySelector('.lucide-settings-2')).not.toBeNull()
  expect(railSettingsBtn.querySelector('.lucide-settings')).toBeNull()
  expect(document.querySelector('[aria-label="Talk"]')).toBeNull()
  expect(document.querySelector('[aria-label="Meeting"]')).toBeNull()
  expect(document.querySelector('[aria-label="Secrets"]')).toBeNull()
  expect(document.querySelector('[aria-label="Whiteboards"]')).toBeNull()
  expect(document.querySelector('[aria-label="Terminals"]')).toBeNull()
  expect(document.querySelector('[aria-label="New note"]')).toBeNull()
  expect(document.querySelector('[aria-label="Boards"]')).toBeNull()
  expect(document.querySelector('[aria-label="Decks"]')).toBeNull()
})

test('Vault highlights active on /secrets and /vault (not Library) and hides when secrets capability is unsupported', async () => {
  for (const path of ['/secrets', '/vault']) {
    mockEnv.pathname = path
    await mount({ open: true })
    expect(row('Vault').item.querySelector('a')?.getAttribute('data-active')).toBe('true')
    expect(row('Library').item.querySelector('button')?.getAttribute('data-active')).toBe('false')
    await unmount()

    await mount({ open: false })
    expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Vault"]')?.getAttribute('data-active')).toBe('true')
    expect(document.querySelector('nav[aria-label="Sidebar"] > button[aria-label="Library"]')?.getAttribute('data-active')).toBeNull()
    await unmount()
  }

  mockEnv.pathname = '/c/root'
  mockEnv.supports = (req) => {
    const methods = (req as { methods?: readonly string[] } | undefined)?.methods
    return !methods?.includes('list_secrets')
  }
  await mount({ open: true })
  expect(document.querySelector('[data-tour="nav-vault"]')).toBeNull()
  await unmount()

  await mount({ open: false })
  expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Vault"]')).toBeNull()
})

test('T-814: /activity and /costs highlight the Agents row and rail icon without standalone Activity or Costs items', async () => {
  for (const path of ['/activity', '/costs']) {
    mockEnv.pathname = path
    await mount({ open: true })
    expect(row('Agents').item.querySelector('a')?.getAttribute('data-active')).toBe('true')
    expect(document.querySelector('a[href="/activity"]')).toBeNull()
    expect(document.querySelector('a[href="/costs"]')).toBeNull()
    await unmount()

    await mount({ open: false })
    expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Agents"]')?.getAttribute('data-active')).toBe('true')
    expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Activity"]')).toBeNull()
    expect(document.querySelector('nav[aria-label="Sidebar"] > a[aria-label="Costs"]')).toBeNull()
    await unmount()
  }
})

test('every sidebar row except Spaces renders both pane and window actions; Library targets /library and keeps popover on row click', async () => {
  await mount()
  const actionRows = ['Inbox', 'Chat', 'Task', 'Agents', 'Projects', 'Library', 'Vault', 'Settings']
  for (const name of actionRows) {
    const r = row(name)
    expect(r.paneButton, `${name} pane button`).not.toBeNull()
    expect(r.button, `${name} window button`).not.toBeNull()
    expect(r.paneButton!.querySelector('.lucide-columns-2')).not.toBeNull()
    expect(r.button!.querySelector('.lucide-app-window')).not.toBeNull()
    expect(r.paneButton!.title).toBe('Open in new pane')
    expect(r.button!.title).toBe('Open in new window')
    expect(r.paneButton!.tabIndex).toBe(0)
    expect(r.button!.tabIndex).toBe(0)
    // No duplicate popout or pane buttons on any row.
    expect(r.item.querySelectorAll('[data-sidebar-row-action="pane"]')).toHaveLength(1)
    expect(r.item.querySelectorAll('[data-sidebar-row-action="window"]')).toHaveLength(1)
    expect(r.item.querySelector('[data-sidebar="popout-action"]')).toBeNull()
  }

  // Spaces is explicitly excluded from open-in-pane / open-in-window actions.
  const spaces = row('Spaces')
  expect(spaces.paneButton).toBeNull()
  expect(spaces.button).toBeNull()
  expect(spaces.item.querySelector('[data-sidebar-row-action]')).toBeNull()

  const pages: [string, string][] = [
    ['Inbox', '/attention'],
    ['Chat', '/new'],
    ['Agents', '/agents'],
    ['Projects', '/tasks'],
    ['Library', '/library'],
    ['Vault', '/secrets'],
    ['Settings', '/settings/appearance'],
  ]
  for (const [name, path] of pages) {
    const { button } = row(name)
    await click(button!)
    expect(openPopout).toHaveBeenLastCalledWith(name === 'Chat' ? { kind: 'page', path, key: expect.any(String) } : { kind: 'page', path })
  }
  // Task opens a standalone new-task tile window.
  await click(row('Task').button!)
  expect(openPopout).toHaveBeenLastCalledWith({
    kind: 'tile',
    tile: 'new-task',
    session: 'draft:new-task',
    props: { project: null },
  })
  expect(openPopout).toHaveBeenCalledTimes(pages.length + 1)
  expect(navigate).not.toHaveBeenCalled()
  expect(openNewChat).not.toHaveBeenCalled()
  // Clicking Library's window action did not open the Library popover; clicking the Library row still does.
  expect(document.body.querySelector('[data-library-popover]')).toBeNull()
  await click(row('Library').item.querySelector<HTMLButtonElement>('button[aria-label="Library"]')!)
  expect(document.body.querySelector('[data-library-popover]')).not.toBeNull()
})

test('every sidebar row except Spaces opens its target in a new pane beside the active pane', async () => {
  const ws = tiling(['a'])
  usePanes.getState().select('a')
  await mount()

  const viewRows: [string, string][] = [
    ['Inbox', '/attention'],
    ['Agents', '/agents'],
    ['Projects', '/tasks'],
    ['Library', '/library'],
    ['Vault', '/secrets'],
    ['Settings', '/settings/appearance'],
  ]
  for (const [name, path] of viewRows) {
    usePanes.getState().select('a')
    await click(row(name).paneButton!)
    const leaf = tileLeaf(tileId('view', '', path))
    expect(usePanes.getState().leaves, `${name} leaf`).toContain(leaf)
    expect(ws.view(leaf)!.panelId).not.toBe(ws.view('a')!.panelId)
  }
  // Library pane action never opened the Library popover.
  expect(document.body.querySelector('[data-library-popover]')).toBeNull()

  // Chat pane action opens a fresh draft pane beside 'a'.
  usePanes.getState().select('a')
  const beforeChat = new Set(usePanes.getState().leaves)
  await click(row('Chat').paneButton!)
  const addedChat = usePanes.getState().leaves.filter((l) => !beforeChat.has(l))
  expect(addedChat).toHaveLength(1)
  expect(isDraft(addedChat[0])).toBe(true)

  // Task pane action opens a new-task tile pane beside 'a'.
  usePanes.getState().select('a')
  const beforeTask = new Set(usePanes.getState().leaves)
  await click(row('Task').paneButton!)
  const addedTask = usePanes.getState().leaves.filter((l) => !beforeTask.has(l))
  expect(addedTask).toHaveLength(1)
  expect(addedTask[0]).toMatch(/^tile:new-task::/)
})

test('no THEUTH home row: Inbox is the first row and nothing links to the retired overview', async () => {
  await mount()
  const rows = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].map((el) => el.textContent?.trim() ?? '')
  expect(rows[0]).toMatch(/^Inbox/)
  expect(rows[1]).toMatch(/^Spaces/)
  expect(rows[2]).toMatch(/^Chat/)
  expect(document.body.textContent).not.toContain('THEUTH')
  expect(document.querySelector('[aria-label="theuth home"]')).toBeNull()
  expect(document.querySelector('a[href="/"]')).toBeNull()
  expect(document.querySelector('a[aria-label="New chat"]')!.getAttribute('href')).toBe('/new')
})

test('collapsed on a desktop: the icon rail, its toggle expanding it again; expanded, the same toggle collapses it to the rail', async () => {
  await mount({ open: false })
  expect(document.querySelector('[data-sidebar="menu-item"]')).toBeNull()
  expect(document.querySelector('[data-rail-sections]')).not.toBeNull()
  const labels = [...document.querySelectorAll<HTMLElement>('[data-slot="sidebar"] [aria-label]')].map((el) => el.getAttribute('aria-label'))
  for (const name of ['Expand sidebar', 'Broadcast…', 'Inbox', 'Spaces', 'New chat', 'New task', 'Agents', 'Projects', 'Library', 'Vault', 'Settings'])
    expect(labels).toContain(name)
  for (const absent of ['Activity', 'Costs', 'Talk', 'Talk (running)', 'Meeting', 'Secrets', 'Whiteboards', 'Terminals', 'New note', 'Boards', 'Decks'])
    expect(labels).not.toContain(absent)
  // No row action buttons beside icons in the collapsed rail when idle.
  expect(document.querySelector('[data-sidebar-row-action]')).toBeNull()
  expect(document.querySelector('button[aria-label="Open in new window"]')).toBeNull()
  expect(document.querySelector('[data-slot="sidebar"]')!.getAttribute('data-collapsible')).toBe('icon')
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="Expand sidebar"]')!)
  expect(row('Chat').item).toBeDefined()
  expect(document.querySelector('[data-rail-sections]')).toBeNull()
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="Collapse sidebar"]')!)
  expect(document.querySelector('[data-rail-sections]')).not.toBeNull()
})

// iPad: the iOS webview can leave `100svh` stale and short for the life of the page; a container sized by it squeezed the
// rail's scrolling middle (Inbox … the section icons) to nothing between its header and Settings until the app restarted.
test('rail and expanded sidebar take the shell\'s band height, never a viewport unit; the rail\'s middle scrolls instead of collapsing', async () => {
  const container = () => document.querySelector<HTMLElement>('[data-slot="sidebar-container"]')!.className.split(/\s+/)
  const viewportUnit = (classes: string[]) => classes.filter((c) => /\d*[sdl]?vh\b|-screen\b/.test(c))
  await mount({ open: false })
  expect(container()).toContain('h-band')
  expect(viewportUnit(container())).toEqual([])
  const nav = document.querySelector<HTMLElement>('nav[aria-label="Sidebar"]')!
  expect(nav.className.split(/\s+/)).toEqual(expect.arrayContaining(['flex-1', 'min-h-0', 'overflow-y-auto']))
  expect(nav.querySelector('[aria-label="New chat"]')).not.toBeNull()
  expect(nav.querySelector('[data-rail-sections]')).not.toBeNull()
  // Its header and Settings keep their size; only the middle gives way.
  expect(nav.previousElementSibling!.className).toContain('shrink-0')
  expect(nav.nextElementSibling!.className).toContain('shrink-0')
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="Expand sidebar"]')!)
  expect(container()).toContain('h-band')
  expect(viewportUnit(container())).toEqual([])
})

test('the rail settles its middle once mounted and again when the container ends its width transition (not other transitions)', async () => {
  await mount({ open: false })
  const nav = document.querySelector<HTMLElement>('nav[aria-label="Sidebar"]')!
  const pos = { left: 0 }
  Object.defineProperty(nav, 'scrollLeft', { get: () => pos.left, set: (v: number) => (pos.left = v) })
  pos.left = 80
  await act(async () => new Promise((r) => requestAnimationFrame(() => r(undefined))))
  expect(pos.left).toBe(0)
  const container = document.querySelector<HTMLElement>('[data-slot="sidebar-container"]')!
  const end = (target: HTMLElement, propertyName: string) => {
    const e = new Event('transitionend', { bubbles: true }) as TransitionEvent
    Object.defineProperty(e, 'propertyName', { value: propertyName })
    target.dispatchEvent(e)
  }
  pos.left = 80
  end(container, 'left')
  end(nav.querySelector<HTMLElement>('[aria-label="New chat"]')!, 'width')
  expect(pos.left).toBe(80)
  end(container, 'width')
  expect(pos.left).toBe(0)
})

test('the rail\'s Chat opens a new chat', async () => {
  await mount({ open: false })
  await click(document.querySelector<HTMLElement>('a[aria-label="New chat"]')!)
  expect(openNewChat).toHaveBeenCalledExactlyOnceWith(navigate)
})

test('Inbox is the first row, Spaces sits directly below Inbox with Eye icon, and Chat follows Spaces', async () => {
  await mount()
  const rows = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].map((el) => el.textContent?.trim() ?? '')
  const inbox = rows.findIndex((t) => t.startsWith('Inbox'))
  expect(inbox).toBe(0)
  expect(rows[inbox + 1]).toMatch(/^Spaces/)
  expect(rows[inbox + 2]).toMatch(/^Chat/)
  expect(row('Inbox').item.querySelector('a')!.getAttribute('href')).toBe('/attention')
  expect(row('Inbox').item.querySelector('a > svg')!.getAttribute('class')).toMatch(/\blucide-bird\b/)
  const wsItem = row('Spaces').item
  expect(wsItem.querySelector('.lucide-eye')).not.toBeNull()
  expect(wsItem.querySelector('.lucide-layout-dashboard')).toBeNull()
  expect(wsItem.querySelector('[data-active-workspace-name]')?.textContent).toBe('Main')
  // Single row — workspaces are never listed as sub-rows in the sidebar, and no dialog chevron on desktop.
  expect(wsItem.querySelectorAll('li').length).toBe(0)
  expect(wsItem.querySelector('button[aria-label="Switch space"]')).toBeNull()

  // On expanded desktop, a keyboard-style click (detail 0) toggles the anchored Spaces popover (not the centered switcher dialog).
  const switcherSpy = vi.fn()
  window.addEventListener('theuth:workspace-switcher', switcherSpy)
  // The app root (WorkspaceHost) registers the router that every Space switch moves the view with.
  const unregisterNavigate = registerSpaceNavigate(navigate)
  try {
    navigate.mockClear()
    const spacesBtn = wsItem.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
    await click(spacesBtn)
    expect(switcherSpy).not.toHaveBeenCalled()
    expect(navigate).not.toHaveBeenCalled()
    const popover = document.body.querySelector('[data-slot="popover-content"] [data-spaces-popover]')
    expect(popover).not.toBeNull()
    expect(popover!.querySelector('[data-rail-workspace="main"]')).not.toBeNull()

    // Selecting the workspace closes the popover and navigates.
    await click(popover!.querySelector<HTMLButtonElement>('[data-rail-workspace="main"]')!)
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    expect(navigate).toHaveBeenCalledTimes(1)

    // Right-click on expanded desktop opens the centered switcher dialog (same as the collapsed rail), not the popover.
    await act(async () => {
      spacesBtn.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    expect(switcherSpy).toHaveBeenCalledTimes(1)
    expect(document.body.querySelector('[data-slot="popover-content"] [data-spaces-popover]')).toBeNull()
  } finally {
    unregisterNavigate()
    window.removeEventListener('theuth:workspace-switcher', switcherSpy)
  }
})

test('every New chat press opens a fresh window (its own label); a second Vault press brings the same window forward', async () => {
  await mount()
  const labels = async (name: string) => {
    vi.mocked(openPopout).mockClear()
    await click(row(name).button!)
    await click(row(name).button!)
    return vi.mocked(openPopout).mock.calls.map(([t]: [PopoutTarget]) => popoutLabel(t))
  }
  const [first, second] = await labels('Chat')
  expect(first).toMatch(/^popout-page-new-/)
  expect(second).toMatch(/^popout-page-new-/)
  expect(first).not.toBe(second)
  expect(await labels('Vault')).toEqual(['popout-page-secrets', 'popout-page-secrets'])
})

test('when popouts are unsupported (e.g. iOS/iPad): new-window buttons are hidden while new-pane buttons stay', async () => {
  vi.mocked(canPopout).mockReturnValue(false)
  await mount()
  expect(document.querySelector('[data-sidebar-row-action="window"]')).toBeNull()
  expect(document.querySelector('button[aria-label$="in new window"]')).toBeNull()
  for (const name of ['Inbox', 'Chat', 'Task', 'Agents', 'Projects', 'Library', 'Vault', 'Settings']) {
    expect(row(name).button).toBeNull()
    expect(row(name).paneButton).not.toBeNull()
  }
  expect(row('Spaces').paneButton).toBeNull()
  vi.mocked(canPopout).mockReturnValue(true)
})

test('collapsed rail hosts open-in-pane and open-in-window actions inside the hover RailTip popover (and respects canPopout)', async () => {
  const ws = tiling(['a'])
  usePanes.getState().select('a')
  await mount({ open: false })

  const ptr = (type: string) =>
    Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true }), { pointerId: 1, pointerType: 'mouse' })

  // Hovering Vault rail icon opens its RailTip popover with both actions.
  const vaultIcon = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="Vault"]')!
  await act(async () => {
    vaultIcon.dispatchEvent(ptr('pointerover'))
    vaultIcon.dispatchEvent(ptr('pointerenter'))
  })
  const tip = document.body.querySelector('[data-rail-tip="Vault"]')!
  expect(tip).not.toBeNull()
  const paneBtn = tip.querySelector<HTMLButtonElement>('button[aria-label="Open Vault in new pane"]')!
  const winBtn = tip.querySelector<HTMLButtonElement>('button[aria-label="Open Vault in new window"]')!
  expect(paneBtn).not.toBeNull()
  expect(winBtn).not.toBeNull()

  await click(winBtn)
  expect(openPopout).toHaveBeenCalledWith({ kind: 'page', path: '/secrets' })
  expect(document.body.querySelector('[data-rail-tip="Vault"]')).toBeNull()

  // Re-hover and click pane button -> splits /secrets beside 'a'.
  await act(async () => {
    vaultIcon.dispatchEvent(ptr('pointerover'))
    vaultIcon.dispatchEvent(ptr('pointerenter'))
  })
  const paneBtn2 = document.body.querySelector<HTMLButtonElement>('[data-rail-tip="Vault"] button[aria-label="Open Vault in new pane"]')!
  await click(paneBtn2)
  const vaultLeaf = tileLeaf(tileId('view', '', '/secrets'))
  expect(usePanes.getState().leaves).toContain(vaultLeaf)
  expect(ws.view(vaultLeaf)!.panelId).not.toBe(ws.view('a')!.panelId)

  // When canPopout() is false, the RailTip popover hides the new-window button.
  await unmount()
  vi.mocked(canPopout).mockReturnValue(false)
  await mount({ open: false })
  const agentsIcon = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[aria-label="Agents"]')!
  await act(async () => {
    agentsIcon.dispatchEvent(ptr('pointerover'))
    agentsIcon.dispatchEvent(ptr('pointerenter'))
  })
  const agentsTip = document.body.querySelector('[data-rail-tip="Agents"]')!
  expect(agentsTip).not.toBeNull()
  expect(agentsTip.querySelector('button[aria-label="Open Agents in new pane"]')).not.toBeNull()
  expect(agentsTip.querySelector('button[aria-label="Open Agents in new window"]')).toBeNull()
})

test('New task sits directly below Chat and opens the global task modal from expanded sidebar and collapsed rail', async () => {
  await mount()
  const rows = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].map((el) => el.textContent?.trim() ?? '')
  const chatIdx = rows.findIndex((t) => t.startsWith('Chat'))
  expect(chatIdx).toBeGreaterThanOrEqual(0)
  expect(rows[chatIdx + 1]).toBe('Task')
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="New task"]')!)
  expect(openNewTaskModal).toHaveBeenCalledTimes(1)

  await unmount()
  await mount({ open: false })
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="New task"]')!)
  expect(openNewTaskModal).toHaveBeenCalledTimes(2)
})

test('every draggable sidebar row (all 7 + Settings) is a drag source with the right pane payload in both expanded sidebar and collapsed rail', async () => {
  type Expected =
    | { kind: 'view'; path: string; title: string }
    | { kind: 'draft'; title: string }
    | { kind: 'deferred'; title: string }

  const cases: {
    expanded: () => HTMLElement
    railLabel: string
    expected: Expected
  }[] = [
    { expanded: () => row('Inbox').item.querySelector('a')!, railLabel: 'Inbox', expected: { kind: 'view', path: '/attention', title: 'Inbox' } },
    { expanded: () => row('Chat').item.querySelector('a')!, railLabel: 'New chat', expected: { kind: 'draft', title: 'New chat' } },
    { expanded: () => row('Task').item.querySelector('button')!, railLabel: 'New task', expected: { kind: 'deferred', title: 'New task' } },
    { expanded: () => row('Agents').item.querySelector('a')!, railLabel: 'Agents', expected: { kind: 'view', path: '/agents', title: 'Agents' } },
    { expanded: () => row('Projects').item.querySelector('a')!, railLabel: 'Projects', expected: { kind: 'view', path: '/tasks', title: 'Projects' } },
    { expanded: () => row('Library').item.querySelector('button')!, railLabel: 'Library', expected: { kind: 'view', path: '/library', title: 'Library' } },
    { expanded: () => row('Vault').item.querySelector('a')!, railLabel: 'Vault', expected: { kind: 'view', path: '/secrets', title: 'Vault' } },
    { expanded: () => row('Settings').item.querySelector('button')!, railLabel: 'Settings', expected: { kind: 'view', path: '/settings/appearance', title: 'Settings' } },
  ]

  const ptr = (type: string, clientX: number, clientY: number) =>
    Object.assign(
      new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }),
      { pointerId: 1, pointerType: 'mouse' },
    )

  const verifyDrag = async (el: HTMLElement, expected: Expected) => {
    usePanes.setState({ drag: null })
    expect(el.getAttribute('draggable')).toBe('false')
    expect(el.getAttribute('data-drag-row')).toBe('true')
    el.setPointerCapture = () => {}
    el.releasePointerCapture = () => {}
    el.hasPointerCapture = () => false
    await act(async () => {
      el.dispatchEvent(ptr('pointerdown', 10, 10))
    })
    await act(async () => {
      el.dispatchEvent(ptr('pointermove', 40, 10))
    })
    const live = usePanes.getState().drag
    expect(live).not.toBeNull()
    expect(live!.title).toBe(expected.title)
    if (expected.kind === 'view') {
      expect(live!.payload).toEqual({ kind: 'view', path: expected.path, title: expected.title })
    } else if (expected.kind === 'draft') {
      expect(isDraft(live!.session)).toBe(true)
    } else {
      expect(live!.session).toBe('')
      expect(live!.payload).toBeUndefined()
    }
    await act(async () => {
      el.dispatchEvent(ptr('pointercancel', 40, 10))
    })
    expect(usePanes.getState().drag).toBeNull()
  }

  await mount({ open: true })
  for (const c of cases) {
    await verifyDrag(c.expanded(), c.expected)
  }

  await unmount()
  await mount({ open: false })
  for (const c of cases) {
    const railEl = document.querySelector<HTMLElement>(`[data-slot="sidebar"] [aria-label="${c.railLabel}"]`)!
    expect(railEl).not.toBeNull()
    await verifyDrag(railEl, c.expected)
  }
})

test('collapsed rail toggle clears iPadOS window controls on iPad only; macOS, web, iPhone and expanded sidebar are unchanged', async () => {
  const IPAD_PT = 'pt-[max(52px,calc(var(--safe-top,0px)+44px))]'
  const withPlatform = async (
    opts: { userAgent: string; maxTouchPoints: number; tauri: boolean; open?: boolean },
    check: () => void,
  ) => {
    const win = window as unknown as Record<string, unknown>
    const hadTauri = '__TAURI_INTERNALS__' in win
    const prevTauri = win.__TAURI_INTERNALS__
    if (opts.tauri) win.__TAURI_INTERNALS__ = { metadata: { currentWindow: { label: 'main' } } }
    else delete win.__TAURI_INTERNALS__
    vi.stubGlobal('navigator', { userAgent: opts.userAgent, maxTouchPoints: opts.maxTouchPoints })
    try {
      await mount({ open: opts.open ?? false })
      check()
    } finally {
      await unmount()
      vi.unstubAllGlobals()
      if (hadTauri) win.__TAURI_INTERNALS__ = prevTauri
      else delete win.__TAURI_INTERNALS__
    }
  }
  const topControlsClasses = () => {
    const expandBtn = document.querySelector<HTMLButtonElement>('[data-sidebar="rail-surface"] button[aria-label="Expand sidebar"]')!
    return expandBtn.parentElement!.className.split(/\s+/)
  }

  // iPad Tauri shell (desktop-class Macintosh UA + multi-touch)
  await withPlatform(
    { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', maxTouchPoints: 5, tauri: true },
    () => {
      expect(document.querySelector('[data-sidebar="rail-surface"] > [data-tauri-drag-region]')).toBeNull()
      const cls = topControlsClasses()
      expect(cls).toContain(IPAD_PT)
      expect(cls).not.toContain('pt-2')
    },
  )

  // iPad Tauri shell (iPad UA)
  await withPlatform(
    { userAgent: 'Mozilla/5.0 (iPad; CPU OS 17_4 like Mac OS X) AppleWebKit/605.1.15', maxTouchPoints: 5, tauri: true },
    () => {
      expect(document.querySelector('[data-sidebar="rail-surface"] > [data-tauri-drag-region]')).toBeNull()
      const cls = topControlsClasses()
      expect(cls).toContain(IPAD_PT)
      expect(cls).not.toContain('pt-2')
    },
  )

  // Expanded sidebar on iPad is unchanged
  await withPlatform(
    { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', maxTouchPoints: 5, tauri: true, open: true },
    () => {
      const header = document.querySelector<HTMLElement>('[data-slot="sidebar-header"]')!
      const cls = header.className.split(/\s+/)
      expect(cls).not.toContain(IPAD_PT)
      expect(cls).not.toContain('pl-20')
    },
  )

  // macOS desktop Tauri shell keeps its 52px traffic-light drag strip
  await withPlatform(
    { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', maxTouchPoints: 0, tauri: true },
    () => {
      const drag = document.querySelector<HTMLElement>('[data-sidebar="rail-surface"] > [data-tauri-drag-region]')
      expect(drag).not.toBeNull()
      expect(drag!.className.split(/\s+/)).toContain('h-[52px]')
      const cls = topControlsClasses()
      expect(cls).not.toContain(IPAD_PT)
      expect(cls).not.toContain('pt-2')
    },
  )

  // Web (even Safari on iPad without Tauri shell) stays unchanged with pt-2
  await withPlatform(
    { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', maxTouchPoints: 5, tauri: false },
    () => {
      expect(document.querySelector('[data-sidebar="rail-surface"] > [data-tauri-drag-region]')).toBeNull()
      const cls = topControlsClasses()
      expect(cls).toContain('pt-2')
      expect(cls).not.toContain(IPAD_PT)
    },
  )

  // iPhone Tauri shell stays unchanged with pt-2
  await withPlatform(
    { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15', maxTouchPoints: 5, tauri: true },
    () => {
      expect(document.querySelector('[data-sidebar="rail-surface"] > [data-tauri-drag-region]')).toBeNull()
      const cls = topControlsClasses()
      expect(cls).toContain('pt-2')
      expect(cls).not.toContain(IPAD_PT)
    },
  )
})

function stubMatchMedia(matcher: (query: string) => boolean) {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: matcher(query),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  return () => {
    window.matchMedia = prev
  }
}

test('on phone (isMobile): SidebarRowActions and Chat shortcut hint are hidden, and tapping any row closes the mobile sheet', async () => {
  const restoreMedia = stubMatchMedia((q) => q.includes('max-width: 767px'))
  let controls: ReturnType<typeof useSidebar> | null = null
  function Capture() {
    controls = useSidebar()
    return null
  }
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient()
  try {
    const shell = createElement(
      SidebarProvider,
      { rail: true, defaultOpen: true },
      createElement(Capture),
      createElement(AppSidebar, { session: 'root' }),
    )
    await act(async () => root.render(createElement(QueryClientProvider, { client, children: shell })))
    expect(controls!.isMobile).toBe(true)

    const openSheet = async () => {
      await act(async () => controls!.setOpenMobile(true))
      expect(document.querySelector('[data-mobile="true"]')).not.toBeNull()
    }

    await openSheet()
    // No SidebarRowActions (pane or window) anywhere in the mobile sidebar sheet.
    expect(document.querySelector('[data-sidebar-row-action]')).toBeNull()
    expect(document.querySelector('button[aria-label$="in new pane"]')).toBeNull()
    expect(document.querySelector('button[aria-label$="in new window"]')).toBeNull()
    for (const name of ['Inbox', 'Chat', 'Task', 'Agents', 'Projects', 'Library', 'Vault', 'Settings']) {
      expect(row(name).paneButton, `${name} pane button`).toBeNull()
      expect(row(name).button, `${name} window button`).toBeNull()
    }
    expect(document.querySelector('a[href="/activity"]')).toBeNull()
    expect(document.querySelector('a[href="/costs"]')).toBeNull()

    // Chat row hides the keyboard-shortcut hint on phone.
    expect(row('Chat').item.textContent?.trim()).toBe('Chat')

    // Tapping each link row closes the mobile sheet even when href has not changed yet.
    for (const name of ['Inbox', 'Agents', 'Projects', 'Vault']) {
      await openSheet()
      const link = row(name).item.querySelector<HTMLAnchorElement>('a')!
      await act(async () => {
        link.addEventListener('click', (e) => e.preventDefault(), { once: true })
        link.click()
      })
      expect(controls!.openMobile, `${name} closes mobile sheet`).toBe(false)
    }

    // Chat row opens new chat and closes the mobile sheet.
    await openSheet()
    await click(row('Chat').item.querySelector<HTMLAnchorElement>('a[aria-label="New chat"]')!)
    expect(openNewChat).toHaveBeenCalledWith(navigate)
    expect(controls!.openMobile).toBe(false)

    // Task row opens the task modal and closes the mobile sheet.
    await openSheet()
    await click(row('Task').item.querySelector<HTMLButtonElement>('button[aria-label="New task"]')!)
    expect(openNewTaskModal).toHaveBeenCalledTimes(1)
    expect(controls!.openMobile).toBe(false)

    // Settings row routes to /settings full screen and closes the mobile sheet.
    await openSheet()
    await click(row('Settings').item.querySelector<HTMLButtonElement>('button')!)
    expect(navigate).toHaveBeenCalledWith({ to: '/settings' })
    expect(controls!.openMobile).toBe(false)

    // Spaces row on phone keeps the Switch space chevron (dialog) instead of the desktop popover.
    await openSheet()
    const spacesItem = row('Spaces').item
    const switchBtn = spacesItem.querySelector<HTMLButtonElement>('button[aria-label="Switch space"]')
    expect(switchBtn).not.toBeNull()
    const switcherSpy = vi.fn()
    window.addEventListener('theuth:workspace-switcher', switcherSpy)
    try {
      await click(switchBtn!)
      expect(switcherSpy).toHaveBeenCalledTimes(1)
      expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    } finally {
      window.removeEventListener('theuth:workspace-switcher', switcherSpy)
    }
    await click(spacesItem.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!)
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    expect(controls!.openMobile).toBe(false)
  } finally {
    await act(async () => root.unmount())
    host.remove()
    restoreMedia()
  }
})

test('on iPad (>=768px, coarse pointer): SidebarRowActions pane buttons remain rendered and Chat shortcut hint is hidden', async () => {
  vi.mocked(canPopout).mockReturnValue(false)
  const restoreMedia = stubMatchMedia((q) => q.includes('pointer: coarse'))
  try {
    await mount()
    for (const name of ['Inbox', 'Chat', 'Task', 'Agents', 'Projects', 'Library', 'Vault', 'Settings']) {
      expect(row(name).paneButton, `iPad ${name} pane button`).not.toBeNull()
      expect(row(name).button, `iPad ${name} window button`).toBeNull()
    }
    expect(row('Chat').item.querySelector('[data-shortcut-hint]')).toBeNull()
    expect(row('Chat').item.textContent?.trim()).toBe('Chat')
    expect(document.querySelector('a[href="/activity"]')).toBeNull()
    expect(document.querySelector('a[href="/costs"]')).toBeNull()
  } finally {
    restoreMedia()
  }
})

test('Chat shortcut hint hides on iOS/iPadOS even with a fine pointer, stays visible on desktop, and clears SidebarRowActions with peers', async () => {
  const win = window as unknown as Record<string, unknown>
  const hadTauri = '__TAURI_INTERNALS__' in win
  const prevTauri = win.__TAURI_INTERNALS__
  try {
    // iPad Tauri shell with fine pointer (e.g. trackpad/keyboard attached): still hides shortcut hint.
    win.__TAURI_INTERNALS__ = { metadata: { currentWindow: { label: 'main' } } }
    vi.stubGlobal('navigator', {
      userAgent: 'Mozilla/5.0 (iPad; CPU OS 18_4 like Mac OS X) AppleWebKit/605.1.15',
      maxTouchPoints: 5,
    })
    await mount()
    expect(row('Chat').item.querySelector('[data-shortcut-hint]')).toBeNull()
    expect(row('Chat').item.textContent?.trim()).toBe('Chat')
    await unmount()

    // Desktop with paired peers: shortcut hint renders, carries pointer-coarse:hidden, and Chat button overrides
    // `group-has-data-[sidebar=menu-action]/menu-item:pr-8` so hint never overlaps SidebarRowActions at `right-7`.
    vi.unstubAllGlobals()
    if (hadTauri) win.__TAURI_INTERNALS__ = prevTauri
    else delete win.__TAURI_INTERNALS__
    mockEnv.peers = true
    await mount()
    const chatRow = row('Chat').item
    const hint = chatRow.querySelector<HTMLElement>('[data-shortcut-hint]')
    expect(hint).not.toBeNull()
    expect(hint!.className.split(/\s+/)).toContain('pointer-coarse:hidden')
    const chatBtnClasses = chatRow.querySelector<HTMLElement>('[data-sidebar="menu-button"]')!.className.split(/\s+/)
    expect(chatBtnClasses).toContain('pr-21')
    expect(chatBtnClasses).toContain('group-has-data-[sidebar=menu-action]/menu-item:pr-21')
    expect(chatBtnClasses).not.toContain('group-has-data-[sidebar=menu-action]/menu-item:pr-8')
  } finally {
    vi.unstubAllGlobals()
    if (hadTauri) win.__TAURI_INTERNALS__ = prevTauri
    else delete win.__TAURI_INTERNALS__
  }
})

test('expanded sidebar scroll container and inner wrapper constrain horizontal overflow (no sideways scroll)', async () => {
  await mount()
  const contentClasses = document.querySelector<HTMLElement>('[data-slot="sidebar-content"]')!.className.split(/\s+/)
  expect(contentClasses).toContain('overflow-x-hidden')
  expect(contentClasses).toContain('overflow-y-auto')
  expect(contentClasses).toContain('min-w-0')
  expect(contentClasses).not.toContain('overflow-auto')
  const innerClasses = document.querySelector<HTMLElement>('[data-slot="sidebar-inner"]')!.className.split(/\s+/)
  expect(innerClasses).toContain('overflow-x-hidden')
  expect(innerClasses).toContain('min-w-0')
})

const pinnedDeck = (id: string, title: string, pin: DeckSummary['pin'], state: DeckSummary['state'] = 'stopped'): DeckSummary => ({
  id,
  title,
  description: '',
  section_count: 1,
  session_id: `s-${id}`,
  state,
  stale: false,
  pin,
  updated_ms: 1_700_000_000_000,
})
const seedDecks = (qc: QueryClient) =>
  qc.setQueryData(['decks', 50], [
    pinnedDeck('d-second', 'Release Radar', { icon: 'rocket', color: 'faience', label: null, order: 1 }),
    pinnedDeck('d-first', 'Ops Pulse', { icon: 'flame', color: 'ochre', label: 'Ops', order: 0 }, 'streaming'),
    pinnedDeck('d-unpinned', 'Scratchpad', null),
  ])

test('pinned decks get one row each after Vault and before the desks, in pin order, with their icon, colour and label; none pinned adds nothing', async () => {
  await mount({ seed: seedDecks })
  const labels = [...document.querySelectorAll<HTMLElement>('[data-sidebar="content"] [data-sidebar="menu-item"]')].map((el) => el.textContent?.trim() ?? '')
  const short = (t: string) => t.replace(/^(Library|Vault).*/, '$1')
  const lib = labels.findIndex((t) => t.startsWith('Library'))
  expect(labels.slice(lib, lib + 2).map(short)).toEqual(['Library', 'Vault'])
  const vault = labels.findIndex((t) => t.startsWith('Vault'))
  expect(vault).toBeGreaterThan(lib)
  expect(labels.slice(vault, vault + 3).map(short)).toEqual(['Vault', 'Ops', 'Release Radar'])
  // Document order: Library < Vault < every pinned row (pin order) < the Desks section.
  const after = (a: Element, b: Element) => !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING)
  const pinnedRows = [...document.querySelectorAll<HTMLElement>('[data-pinned-deck-row]')]
  const desks = document.querySelector('[data-desks-section]')!
  expect(pinnedRows.map((el) => el.getAttribute('data-pinned-deck-row'))).toEqual(['d-first', 'd-second'])
  expect(after(row('Library').item, row('Vault').item)).toBe(true)
  for (const el of pinnedRows) {
    expect(after(row('Library').item, el)).toBe(true)
    expect(after(row('Vault').item, el), 'pinned rows are not between Library and Vault').toBe(true)
    expect(after(el, desks)).toBe(true)
  }
  expect(row('Vault').item.nextElementSibling).toBe(pinnedRows[0])
  expect(pinnedRows.at(-1)!.nextElementSibling).toBe(desks)
  expect(labels.some((t) => t.startsWith('Scratchpad'))).toBe(false)
  const ops = document.querySelector<HTMLElement>('[data-pinned-deck-row="d-first"]')!
  const link = ops.querySelector('a')!
  expect(link.getAttribute('href')).toBe('/decks/d-first')
  expect(link.getAttribute('aria-label')).toBe('Ops')
  expect(link.querySelector('svg')!.getAttribute('class')).toMatch(/\blucide-flame\b.*\btext-project-ochre\b|\btext-project-ochre\b.*\blucide-flame\b/)
  expect(link.querySelector('[data-pinned-deck-dot="live"]')).not.toBeNull()
  const radar = document.querySelector<HTMLElement>('[data-pinned-deck-row="d-second"]')!
  expect(radar.querySelector('svg')!.getAttribute('class')).toMatch(/\blucide-rocket\b/)
  expect(radar.querySelector('svg')!.getAttribute('class')).toMatch(/\btext-project-faience\b/)
  expect(radar.querySelector('[data-pinned-deck-dot]')).toBeNull()
  // Not hidden in the Library popover.
  expect(document.body.querySelector('[data-library-popover]')).toBeNull()

  await unmount()
  await mount()
  expect(document.querySelector('[data-pinned-deck-row]')).toBeNull()
  // No pinned decks: Vault is directly followed by the Desks section, no wrapper, header or gap between.
  expect(row('Vault').item.nextElementSibling).toBe(document.querySelector('[data-desks-section]'))

  await unmount()
  await mount({ open: false })
  const railNav = document.querySelector('nav[aria-label="Sidebar"]')!
  expect(railNav.querySelector('[data-pinned-deck-rail]')).toBeNull()
  expect(railNav.querySelector(':scope > a[aria-label="Vault"]')!.nextElementSibling).toBe(railNav.querySelector(':scope > [role="separator"]'))
})

test('the open deck\'s row is the active one; opening: plain click tabs into the active pane (or follows the link with no pane), the pane button splits beside, shift-click opens a window', async () => {
  const ws = tiling(['a'])
  usePanes.getState().select('a')
  mockEnv.pathname = '/decks/d-second'
  await mount({ seed: seedDecks })
  let ops = document.querySelector<HTMLElement>('[data-pinned-deck-row="d-first"]')!
  const radar = document.querySelector<HTMLElement>('[data-pinned-deck-row="d-second"]')!
  expect(radar.querySelector('a')!.getAttribute('aria-current')).toBe('page')
  expect(radar.querySelector('[data-sidebar="menu-button"]')!.getAttribute('data-active')).toBe('true')
  expect(ops.querySelector('a')!.getAttribute('aria-current')).toBeNull()
  expect(ops.querySelector('[data-sidebar="menu-button"]')!.getAttribute('data-active')).toBe('false')
  // The Library row is not also lit while a pinned deck is the open page, but still is on an unpinned deck.
  const libraryActive = () => row('Library').item.querySelector('[data-sidebar="menu-button"]')!.getAttribute('data-active')
  expect(libraryActive()).toBe('false')
  await unmount()
  mockEnv.pathname = '/decks/d-unpinned'
  await mount({ seed: seedDecks })
  expect(libraryActive()).toBe('true')
  expect(document.querySelector('[data-pinned-deck-row] [data-active="true"]')).toBeNull()
  await unmount()
  mockEnv.pathname = '/decks/d-second'
  await mount({ seed: seedDecks })
  ops = document.querySelector<HTMLElement>('[data-pinned-deck-row="d-first"]')!

  // With an active pane: plain click opens the pinned deck as a new tab in the active pane (preventing route replacement).
  let prevented: boolean | undefined
  const sink = (e: Event) => { prevented = e.defaultPrevented; e.preventDefault() }
  document.addEventListener('click', sink)
  try {
    await click(ops.querySelector('a')!)
  } finally {
    document.removeEventListener('click', sink)
  }
  expect(prevented).toBe(true)
  const leaf = tileLeaf(tileId('view', '', '/decks/d-first'))
  expect(usePanes.getState().leaves).toContain(leaf)
  expect(ws.view(leaf)!.panelId).toBe(ws.view('a')!.panelId)
  expect(openPopout).not.toHaveBeenCalled()

  await act(async () => ops.querySelector('a')!.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, shiftKey: true })))
  expect(openPopout).toHaveBeenCalledExactlyOnceWith({ kind: 'deck', deck: 'd-first', title: 'Ops' })

  await click(ops.querySelector<HTMLButtonElement>('button[aria-label="Open Ops in new pane"]')!)
  expect(usePanes.getState().leaves).toContain(leaf)
  expect(ws.view(leaf)!.panelId).not.toBe(ws.view('a')!.panelId)

  // With no pane open: plain click is left to the link (not prevented).
  untile()
  prevented = undefined
  document.addEventListener('click', sink)
  try {
    await click(ops.querySelector('a')!)
  } finally {
    document.removeEventListener('click', sink)
  }
  expect(prevented).toBe(false)
})

test('collapsed rail: one icon per pinned deck after Vault (before the separator), in pin order, with icon, colour, hover label, active state and open actions', async () => {
  const ws = tiling(['a'])
  usePanes.getState().select('a')
  mockEnv.pathname = '/decks/d-first'
  await mount({ open: false, seed: seedDecks })
  const navLabels = [
    ...document.querySelectorAll<HTMLElement>('nav[aria-label="Sidebar"] > a[aria-label], nav[aria-label="Sidebar"] > button[aria-label]'),
  ].map((el) => el.getAttribute('aria-label'))
  const lib = navLabels.indexOf('Library')
  expect(navLabels.slice(lib, lib + 2)).toEqual(['Library', 'Vault'])
  const vault = navLabels.indexOf('Vault')
  expect(navLabels.slice(vault, vault + 3)).toEqual(['Vault', 'Ops', 'Release Radar'])
  // Vault < pinned decks (pin order) < the rail separator that precedes RailSections.
  const railNav = document.querySelector('nav[aria-label="Sidebar"]')!
  const vaultItem = railNav.querySelector<HTMLElement>(':scope > a[aria-label="Vault"]')!
  const railDecks = [...railNav.querySelectorAll<HTMLElement>(':scope > a[data-pinned-deck-rail]')]
  const separator = railNav.querySelector<HTMLElement>(':scope > [role="separator"]')!
  const sections = railNav.querySelector<HTMLElement>('[data-rail-sections]')!
  expect(railDecks.map((el) => el.getAttribute('data-pinned-deck-rail'))).toEqual(['d-first', 'd-second'])
  for (const el of railDecks) {
    expect(vaultItem.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(el.compareDocumentPosition(separator) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(el.compareDocumentPosition(sections) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  }
  expect(railDecks.at(-1)!.nextElementSibling).toBe(separator)
  const ops = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[data-pinned-deck-rail="d-first"]')!
  const radar = document.querySelector<HTMLAnchorElement>('nav[aria-label="Sidebar"] > a[data-pinned-deck-rail="d-second"]')!
  expect(ops.getAttribute('href')).toBe('/decks/d-first')
  expect(ops.querySelector('svg')!.getAttribute('class')).toMatch(/\blucide-flame\b/)
  expect(ops.querySelector('svg')!.getAttribute('class')).toMatch(/\btext-project-ochre\b/)
  expect(ops.querySelector('[data-pinned-deck-dot="live"]')).not.toBeNull()
  expect(radar.querySelector('svg')!.getAttribute('class')).toMatch(/\btext-project-faience\b/)
  expect(ops.getAttribute('data-active')).toBe('true')
  expect(ops.getAttribute('aria-current')).toBe('page')
  expect(radar.getAttribute('data-active')).toBeNull()
  expect(document.querySelector('nav[aria-label="Sidebar"] > button[aria-label="Library"]')!.getAttribute('data-active')).toBeNull()

  // Hover shows the deck's label with pane / window actions.
  const ptr = (type: string) => Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true }), { pointerId: 1, pointerType: 'mouse' })
  await act(async () => {
    radar.dispatchEvent(ptr('pointerover'))
    radar.dispatchEvent(ptr('pointerenter'))
  })
  const tip = document.body.querySelector('[data-rail-tip="Release Radar"]')!
  expect(tip).not.toBeNull()
  expect(tip.textContent).toContain('Release Radar')
  await click(tip.querySelector<HTMLButtonElement>('button[aria-label="Open Release Radar in new window"]')!)
  expect(openPopout).toHaveBeenCalledExactlyOnceWith({ kind: 'deck', deck: 'd-second', title: 'Release Radar' })
  await act(async () => {
    radar.dispatchEvent(ptr('pointerover'))
    radar.dispatchEvent(ptr('pointerenter'))
  })
  await click(document.body.querySelector<HTMLButtonElement>('[data-rail-tip="Release Radar"] button[aria-label="Open Release Radar in new pane"]')!)
  const leaf = tileLeaf(tileId('view', '', '/decks/d-second'))
  expect(usePanes.getState().leaves).toContain(leaf)
  expect(ws.view(leaf)!.panelId).not.toBe(ws.view('a')!.panelId)
})

test('pinning a deck adds its row and unpinning removes it at once, in the expanded sidebar and the rail', async () => {
  const apply = (params: Parameters<typeof applyOptimisticDeckPin>[1]) =>
    act(async () => {
      client.setQueriesData({ queryKey: decksKey }, (rows) => applyOptimisticDeckPin(rows, params))
      await new Promise((r) => setTimeout(r, 0)) // react-query notifies observers on a macrotask
    })
  const rows = () => [...document.querySelectorAll('[data-pinned-deck-row]')].map((el) => el.getAttribute('data-pinned-deck-row'))
  const rail = () => [...document.querySelectorAll('[data-pinned-deck-rail]')].map((el) => el.getAttribute('data-pinned-deck-rail'))

  await mount({ seed: seedDecks })
  expect(rows()).toEqual(['d-first', 'd-second'])
  await apply({ deck_id: 'd-first', pinned: false })
  expect(rows()).toEqual(['d-second'])
  await apply({ deck_id: 'd-unpinned', pinned: true, icon: 'star' })
  expect(rows()).toEqual(['d-second', 'd-unpinned'])
  expect(document.querySelector('[data-pinned-deck-row="d-unpinned"] svg')!.getAttribute('class')).toMatch(/\blucide-star\b/)

  await unmount()
  await mount({ open: false, seed: seedDecks })
  expect(rail()).toEqual(['d-first', 'd-second'])
  await apply({ deck_id: 'd-second', pinned: false })
  expect(rail()).toEqual(['d-first'])
  await apply({ deck_id: 'd-first', pinned: false })
  expect(rail()).toEqual([])
})
