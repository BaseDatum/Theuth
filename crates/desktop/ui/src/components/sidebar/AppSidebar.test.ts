import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import type * as Discovery from '@/rpc/discovery'
import type * as RailModule from './Rail'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { notify as toast } from '@/lib/notify'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { openNewChat } from '@/components/chat/NewChatPane'
import { createNote } from '@/components/notes/create'
import { openNewTaskModal } from '@/components/tasks/TaskModal'
import { SidebarProvider } from '@/components/ui/sidebar'
import { isDraft, usePanes } from '@/lib/panes'
import { canPopout, openPopout, popoutLabel, type PopoutTarget } from '@/lib/popout'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import { AppSidebar } from './AppSidebar'

const navigate = vi.fn()
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  useRouterState: ({ select }: { select(s: { location: { href: string; pathname: string } }): unknown }) => select({ location: { href: '/c/root', pathname: '/c/root' } }),
  Link: ({ to, params = {}, ...props }: ComponentProps<'a'> & { to: string; params?: Record<string, string>; preload?: string }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/lib/notify', () => ({ notify: { error: vi.fn() } }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: vi.fn(() => true), openPopout: vi.fn(async () => {}) }))
vi.mock('@/components/notes/create', () => ({ createNote: vi.fn() }))
vi.mock('@/components/tasks/TaskModal', () => ({ openNewTaskModal: vi.fn() }))
vi.mock('@/rpc/discovery', async (original) => ({ ...(await original<typeof Discovery>()), supports: () => true }))
vi.mock('@/rpc/capabilities', () => ({ Capability: ({ children }: { children: ReactNode }) => children, useQuerySupport: () => false }))
vi.mock('@/components/link/EngineSwitcher', () => ({ EngineSwitcher: () => null }))
vi.mock('@/components/hud/AttentionBadge', () => ({ AttentionBadge: () => null }))
vi.mock('@/components/chat/BroadcastDialog', () => ({ BroadcastDialog: () => null, openBroadcastDialog: vi.fn() }))
vi.mock('@/components/chat/NewChatPane', () => ({ NewChatOnMenu: () => null, machineRows: () => [], openNewChat: vi.fn() }))
vi.mock('@/components/meeting/MeetingList', () => ({ useCanRecord: () => true }))
vi.mock('./SearchTrigger', () => ({ SearchTrigger: () => null }))
vi.mock('./SessionList', () => ({ SessionList: () => null }))
vi.mock('./Desks', () => ({ Desks: () => null }))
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
  vi.clearAllMocks()
})
afterEach(async () => {
  await unmount()
  client?.clear()
  document.body.innerHTML = ''
})

/** The row (menu item) whose text starts with `label`, and its popout button (null when it has none). */
const row = (label: string) => {
  const item = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].find((el) => el.textContent?.trim().startsWith(label))!
  return { item, button: item.querySelector<HTMLButtonElement>('button[aria-label="Open in new window"]') }
}
const click = (el: HTMLElement) => act(async () => el.click())

test('expanded sidebar and collapsed rail follow the exact top-to-bottom order, rename Whiteboards to Boards, omit Talk, and give Terminals its own row', async () => {
  await mount()
  const contentRows = [
    ...document.querySelectorAll<HTMLElement>('[data-sidebar="content"] [data-sidebar="menu-item"]'),
  ].map((el) => {
    const text = el.textContent?.trim() ?? ''
    // Workspace includes the active workspace name hint; Chat includes its shortcut chord suffix.
    if (text.startsWith('Workspace')) return 'Workspace'
    return text.startsWith('Chat') ? 'Chat' : text
  })
  expect(contentRows).toEqual([
    'Inbox',
    'Workspace',
    'Chat',
    'Task',
    'Projects',
    'Agents',
    'Terminals',
    'Note',
    'Meeting',
    'Boards',
    'Decks',
    'Secrets',
    'Library',
    'Costs',
  ])
  // No Talk entry anywhere in the sidebar; Whiteboards is renamed to Boards.
  expect(contentRows).not.toContain('Talk')
  expect(contentRows).not.toContain('Whiteboards')
  expect(document.querySelector('[aria-label="Whiteboards"]')).toBeNull()
  expect(document.querySelector('[aria-label="Talk"]')).toBeNull()
  expect(document.querySelector('[aria-label="Boards"]')).not.toBeNull()
  // No terminal button beside New chat inside the Chat row.
  const chatItem = row('Chat').item
  expect(chatItem.querySelector('button[aria-label="Create terminal"]')).toBeNull()
  expect(chatItem.querySelector('button[aria-label="Terminals"]')).toBeNull()
  // Terminals has its own dedicated menu item with the terminal icon.
  const terminalsItem = row('Terminals').item
  expect(terminalsItem.querySelector('button[aria-label="Terminals"]')).not.toBeNull()
  expect(terminalsItem.querySelector('.lucide-terminal')).not.toBeNull()
  // Boards keeps its Presentation icon.
  expect(row('Boards').item.querySelector('.lucide-presentation')).not.toBeNull()
  // Secrets links to /secrets with its Lock icon.
  expect(row('Secrets').item.querySelector('a')!.getAttribute('href')).toBe('/secrets')
  expect(row('Secrets').item.querySelector('a > svg')!.getAttribute('class')).toMatch(/\blucide-lock\b/)

  await unmount()
  await mount({ open: false })
  const navLabels = [
    ...document.querySelectorAll<HTMLElement>('nav[aria-label="Sidebar"] > a[aria-label], nav[aria-label="Sidebar"] > button[aria-label]'),
  ].map((el) => el.getAttribute('aria-label'))
  expect(navLabels).toEqual([
    'Inbox',
    'Workspace',
    'New chat',
    'New task',
    'Projects',
    'Agents',
    'Terminals',
    'New note',
    'Meeting',
    'Boards',
    'Decks',
    'Secrets',
    'Library',
    'Costs',
  ])
  expect(document.querySelector('[aria-label="Talk"]')).toBeNull()
  expect(document.querySelector('[aria-label="Whiteboards"]')).toBeNull()
  expect(document.querySelector('[aria-label="Create terminal"]')).toBeNull()
})

test('every page row pops its own route alone; the click on the button never navigates the shell', async () => {
  await mount()
  const pages: [string, string][] = [
    ['Inbox', '/attention'],
    ['Chat', '/new'],
    ['Projects', '/tasks'],
    ['Agents', '/agents'],
    ['Meeting', '/meetings/new'],
    ['Secrets', '/secrets'],
    ['Library', '/artifacts'],
    ['Costs', '/costs'],
    ['Settings', '/settings/appearance'],
  ]
  for (const [label, path] of pages) {
    const { button } = row(label)
    await click(button!)
    expect(openPopout).toHaveBeenLastCalledWith(label === 'Chat' ? { kind: 'page', path, key: expect.any(String) } : { kind: 'page', path })
  }
  expect(openPopout).toHaveBeenCalledTimes(pages.length)
  expect(navigate).not.toHaveBeenCalled()
  expect(openNewChat).not.toHaveBeenCalled()
})

test('no THEUTH home row: Inbox is the first row and nothing links to the retired overview', async () => {
  await mount()
  const rows = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].map((el) => el.textContent?.trim() ?? '')
  expect(rows[0]).toMatch(/^Inbox/)
  expect(rows[1]).toMatch(/^Workspace/)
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
  for (const name of ['Expand sidebar', 'Broadcast…', 'Inbox', 'New chat', 'New task', 'Projects', 'Agents', 'Terminals', 'New note', 'Meeting', 'Boards', 'Decks', 'Secrets', 'Library', 'Costs', 'Settings'])
    expect(labels).toContain(name)
  expect(labels).not.toContain('Talk')
  expect(labels).not.toContain('Talk (running)')
  expect(labels).not.toContain('Whiteboards')
  // No popout buttons, no "New chat on" in the rail.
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

test('Inbox is the first row, Workspace sits directly below Inbox with LayoutDashboard icon, and Chat follows Workspace', async () => {
  await mount()
  const rows = [...document.querySelectorAll<HTMLElement>('[data-sidebar="menu-item"]')].map((el) => el.textContent?.trim() ?? '')
  const inbox = rows.findIndex((t) => t.startsWith('Inbox'))
  expect(inbox).toBe(0)
  expect(rows[inbox + 1]).toMatch(/^Workspace/)
  expect(rows[inbox + 2]).toMatch(/^Chat/)
  expect(row('Inbox').item.querySelector('a')!.getAttribute('href')).toBe('/attention')
  expect(row('Inbox').item.querySelector('a > svg')!.getAttribute('class')).toMatch(/\blucide-inbox\b/)
  const wsItem = row('Workspace').item
  expect(wsItem.querySelector('.lucide-layout-dashboard')).not.toBeNull()
  expect(wsItem.querySelector('[data-active-workspace-name]')?.textContent).toBe('Main')
  // Clicking the Workspace row opens the active workspace view.
  navigate.mockClear()
  await click(wsItem.querySelector<HTMLButtonElement>('button[aria-label="Workspace"]')!)
  expect(navigate).toHaveBeenCalledTimes(1)
  // Single row — workspaces are never listed as sub-rows in the sidebar.
  expect(wsItem.querySelectorAll('li').length).toBe(0)
  // Hover chevron and right-click open the switcher palette.
  const switcherSpy = vi.fn()
  window.addEventListener('theuth:workspace-switcher', switcherSpy)
  try {
    await click(wsItem.querySelector<HTMLButtonElement>('button[aria-label="Switch workspace"]')!)
    expect(switcherSpy).toHaveBeenCalledTimes(1)
    await act(async () => {
      wsItem.querySelector<HTMLButtonElement>('button[aria-label="Workspace"]')!.dispatchEvent(
        new MouseEvent('contextmenu', { bubbles: true, cancelable: true }),
      )
    })
    expect(switcherSpy).toHaveBeenCalledTimes(2)
  } finally {
    window.removeEventListener('theuth:workspace-switcher', switcherSpy)
  }
})

test('every New chat press opens a fresh window (its own label); a second Costs press brings the same window forward', async () => {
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
  expect(await labels('Costs')).toEqual(['popout-page-costs', 'popout-page-costs'])
})

test('New note creates through the row mutation, then pops the fresh note; a failure toasts and opens nothing', async () => {
  vi.mocked(createNote).mockResolvedValueOnce({ id: 'n1' } as DocSummary)
  await mount()
  await click(row('Note').button!)
  expect(createNote).toHaveBeenCalledTimes(1)
  expect(openPopout).toHaveBeenCalledExactlyOnceWith({ kind: 'note', doc: 'n1', fresh: true })
  expect(navigate).not.toHaveBeenCalled()

  vi.mocked(createNote).mockRejectedValueOnce(new Error('helper down'))
  await click(row('Note').button!)
  expect(toast.error).toHaveBeenCalledExactlyOnceWith('helper down')
  expect(openPopout).toHaveBeenCalledTimes(1)
})

test('iOS (no second windows): no row has the button', async () => {
  vi.mocked(canPopout).mockReturnValue(false)
  await mount()
  expect(document.querySelector('button[aria-label="Open in new window"]')).toBeNull()
  vi.mocked(canPopout).mockReturnValue(true)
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

test('every sidebar row (all 13 in order + Settings) is a drag source with the right pane payload in both expanded sidebar and collapsed rail', async () => {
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
    { expanded: () => row('Projects').item.querySelector('a')!, railLabel: 'Projects', expected: { kind: 'view', path: '/tasks', title: 'Projects' } },
    { expanded: () => row('Agents').item.querySelector('a')!, railLabel: 'Agents', expected: { kind: 'view', path: '/agents', title: 'Agents' } },
    { expanded: () => row('Terminals').item.querySelector('button')!, railLabel: 'Terminals', expected: { kind: 'deferred', title: 'New terminal' } },
    { expanded: () => row('Note').item.querySelector('button')!, railLabel: 'New note', expected: { kind: 'deferred', title: 'New note' } },
    { expanded: () => row('Meeting').item.querySelector('a')!, railLabel: 'Meeting', expected: { kind: 'view', path: '/meetings/new', title: 'Meeting' } },
    { expanded: () => row('Boards').item.querySelector('button')!, railLabel: 'Boards', expected: { kind: 'view', path: '/whiteboards', title: 'Boards' } },
    { expanded: () => row('Decks').item.querySelector('button')!, railLabel: 'Decks', expected: { kind: 'view', path: '/decks', title: 'Decks' } },
    { expanded: () => row('Secrets').item.querySelector('a')!, railLabel: 'Secrets', expected: { kind: 'view', path: '/secrets', title: 'Secrets' } },
    { expanded: () => row('Library').item.querySelector('a')!, railLabel: 'Library', expected: { kind: 'view', path: '/artifacts', title: 'Library' } },
    { expanded: () => row('Costs').item.querySelector('a')!, railLabel: 'Costs', expected: { kind: 'view', path: '/costs', title: 'Costs' } },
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

test('pinned decks appear directly below Decks (and before Secrets) in both expanded sidebar and collapsed rail', async () => {
  await mount({
    open: true,
    seed: (qc) => {
      qc.setQueryData(['decks', 50], [
        {
          id: 'd-second',
          title: 'Release Radar',
          description: '',
          section_count: 2,
          session_id: 's2',
          state: 'stopped',
          stale: false,
          pin: { icon: 'rocket', color: 'faience', label: null, order: 1 },
          updated_ms: 1_700_000_000_000,
        },
        {
          id: 'd-first',
          title: 'Ops Pulse',
          description: '',
          section_count: 3,
          session_id: 's1',
          state: 'streaming',
          stale: false,
          pin: { icon: 'flame', color: 'ochre', label: 'Ops', order: 0 },
          updated_ms: 1_700_000_000_000,
        },
        {
          id: 'd-unpinned',
          title: 'Scratchpad',
          description: '',
          section_count: 1,
          session_id: 's3',
          state: 'stopped',
          stale: false,
          pin: null,
          updated_ms: 1_700_000_000_000,
        },
      ])
    },
  })

  const expandedRows = [
    ...document.querySelectorAll<HTMLElement>('[data-sidebar="content"] [data-sidebar="menu-item"]'),
  ].map((el) => {
    const text = el.textContent?.trim() ?? ''
    if (text.startsWith('Workspace')) return 'Workspace'
    return text.startsWith('Chat') ? 'Chat' : text
  })
  const decksIdx = expandedRows.indexOf('Decks')
  expect(decksIdx).toBeGreaterThan(-1)
  expect(expandedRows.slice(decksIdx, decksIdx + 4)).toEqual([
    'Decks',
    'Ops',
    'Release Radar',
    'Secrets',
  ])
  expect(expandedRows).not.toContain('Scratchpad')

  // Collapse to rail and verify pinned icons sit directly below Decks and before Secrets.
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="Collapse sidebar"]')!)
  const navLabels = [
    ...document.querySelectorAll<HTMLElement>('nav[aria-label="Sidebar"] > a[aria-label], nav[aria-label="Sidebar"] > button[aria-label]'),
  ].map((el) => el.getAttribute('aria-label'))
  const railDecksIdx = navLabels.indexOf('Decks')
  expect(railDecksIdx).toBeGreaterThan(-1)
  expect(navLabels.slice(railDecksIdx, railDecksIdx + 4)).toEqual([
    'Decks',
    'Ops',
    'Release Radar',
    'Secrets',
  ])
})
