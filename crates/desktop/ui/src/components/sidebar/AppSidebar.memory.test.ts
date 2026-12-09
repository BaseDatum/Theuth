import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import type * as Discovery from '@/rpc/discovery'
import type * as RailModule from './Rail'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider, useSidebar } from '@/components/ui/sidebar'
import { queryKeys } from '@/lib/rpc'
import { usePanes } from '@/lib/panes'
import { useSidebarMemory } from '@/lib/sidebar-memory'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { AgentInfo } from '@/store/ui-events'
import { AppSidebar } from './AppSidebar'
import { Branch } from './AgentTree'

// The sidebar closing and reopening (a phone's Sheet unmounts its content; a relaunch rebuilds it) must put the owner
// back where he was: the same folded groups, Archived open, subagent trees expanded, and the same scroll offset.

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select(s: { location: { href: string; pathname: string } }): unknown }) => select({ location: { href: '/c/a1', pathname: '/c/a1' } }),
  Link: ({ to, params = {}, ...props }: ComponentProps<'a'> & { to: string; params?: Record<string, string>; preload?: string }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/lib/notify', () => ({ notify: { error: vi.fn() } }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: () => true, openPopout: vi.fn(async () => {}) }))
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
vi.mock('./SearchTrigger', () => ({ SearchTrigger: () => null }))
vi.mock('./Desks', () => ({ Desks: () => null }))
vi.mock('./Rail', async (original) => ({ ...(await original<typeof RailModule>()), RailSections: () => null }))

const session = (id: string, project: string | null, updated_at: string, archived = false): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id, created_at: updated_at, updated_at, title: id, tags: [], model: 'm', parent: null, name: null, effort: null, agent: null, cwd: null,
    pinned: false, archived, project, notebook: null, retention: 'durable', running: false, owner: '', epoch: 1, memory: 'epochs', here: true,
  })
const sessions = [
  session('a1', 'alpha', '2026-01-04T00:00:00Z'),
  session('a2', 'alpha', '2026-01-03T00:00:00Z'),
  session('b1', 'beta', '2026-01-02T00:00:00Z'),
  session('old', 'beta', '2026-01-01T00:00:00Z', true),
]

// jsdom has no layout: give every element a settable scroll offset over a tall, 800 px viewport, clamped like a browser.
const tops = new WeakMap<Element, number>()
const protoTop = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop')
const protoHeight = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollHeight')
const protoClient = Object.getOwnPropertyDescriptor(Element.prototype, 'clientHeight')
const protoOffsetH = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight')
const protoOffsetW = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetWidth')
beforeEach(() => {
  Object.defineProperty(Element.prototype, 'scrollHeight', { configurable: true, get: () => 5000 })
  Object.defineProperty(Element.prototype, 'clientHeight', { configurable: true, get: () => 800 })
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { configurable: true, get: () => 800 })
  Object.defineProperty(HTMLElement.prototype, 'offsetWidth', { configurable: true, get: () => 260 })
  Object.defineProperty(Element.prototype, 'scrollTop', {
    configurable: true,
    get(this: Element) {
      return tops.get(this) ?? 0
    },
    set(this: Element, v: number) {
      tops.set(this, Math.max(0, Math.min(v, 5000 - 800)))
      this.dispatchEvent(new Event('scroll'))
    },
  })
  localStorage.clear()
  useSidebarMemory.setState({ folded: [], archivedOpen: false, branches: [], scroll: null })
})
afterEach(async () => {
  await unmount()
  for (const [k, d] of [['scrollTop', protoTop], ['scrollHeight', protoHeight], ['clientHeight', protoClient]] as const)
    if (d) Object.defineProperty(Element.prototype, k, d)
    else delete (Element.prototype as unknown as Record<string, unknown>)[k]
  for (const [k, d] of [['offsetHeight', protoOffsetH], ['offsetWidth', protoOffsetW]] as const)
    if (d) Object.defineProperty(HTMLElement.prototype, k, d)
    else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[k]
  window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }) as unknown as MediaQueryList
  usePanes.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, layout: null })) }))
  client?.clear()
  document.body.innerHTML = ''
})

let unmount = async () => {}
let client: QueryClient
let sidebar: ReturnType<typeof useSidebar>
const Probe = () => {
  sidebar = useSidebar()
  return null
}
/** Mount the real sidebar over a seeded chat list; `phone` makes it the Sheet (open on demand), else the desktop sidebar. */
async function mount(phone = false) {
  window.matchMedia = () => ({ matches: phone, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }) as unknown as MediaQueryList
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient()
  client.setQueryData(queryKeys.sessions, sessions)
  const shell = createElement(SidebarProvider, { rail: true, defaultOpen: true }, createElement(Probe), createElement(AppSidebar, { session: 'elsewhere' }))
  await act(async () => root.render(createElement(QueryClientProvider, { client, children: shell })))
  unmount = async () => {
    await act(async () => root.unmount())
    unmount = async () => {}
  }
}
const scroller = () => document.querySelector<HTMLElement>('[data-sidebar="content"]')
const header = (name: string) => [...document.querySelectorAll<HTMLButtonElement>('button[aria-expanded]')].find((b) => b.textContent?.trim().startsWith(name))
const click = (el: HTMLElement) => act(async () => el.click())
const rowIds = () => [...document.querySelectorAll('[data-index]')].map((li) => li.querySelector('a[href^="/c/"]')?.getAttribute('href')?.slice(3) ?? li.textContent?.trim())

test('a folded group, an open Archived list and the scroll offset are back after the sidebar is torn down and rebuilt', async () => {
  await mount()
  expect(header('alpha')?.getAttribute('aria-expanded')).toBe('true')
  expect(header('Archived')?.getAttribute('aria-expanded')).toBe('false')
  await click(header('alpha')!)
  await click(header('Archived')!)
  expect(header('alpha')?.getAttribute('aria-expanded')).toBe('false')
  expect(header('Archived')?.getAttribute('aria-expanded')).toBe('true')
  await act(async () => {
    scroller()!.scrollTop = 240
  })

  await unmount()
  await mount()
  expect(header('alpha')?.getAttribute('aria-expanded')).toBe('false')
  expect(header('beta')?.getAttribute('aria-expanded')).toBe('true')
  expect(header('Archived')?.getAttribute('aria-expanded')).toBe('true')
  expect(rowIds()).not.toContain('a2')
  expect(rowIds()).toContain('old')
  expect(scroller()!.scrollTop).toBe(240)
})

test('phone Sheet: open, fold a group, scroll, close, reopen — the Sheet shows the same fold and offset', async () => {
  await mount(true)
  expect(scroller()).toBeNull()
  await act(async () => sidebar.setOpenMobile(true))
  expect(scroller()).not.toBeNull()
  expect(scroller()!.scrollTop).toBe(0)
  await click(header('beta')!)
  await act(async () => {
    scroller()!.scrollTop = 333
  })
  await act(async () => sidebar.setOpenMobile(false))
  expect(scroller()).toBeNull()

  await act(async () => sidebar.setOpenMobile(true))
  expect(header('beta')?.getAttribute('aria-expanded')).toBe('false')
  expect(header('alpha')?.getAttribute('aria-expanded')).toBe('true')
  expect(scroller()!.scrollTop).toBe(333)
})

test('a restore that is clamped by a still-short list is not saved over the remembered offset, and lands once the list is tall enough', async () => {
  useSidebarMemory.setState({ scroll: { space: usePanes.getState().activeWorkspaceId, top: 900 } })
  let height = 700
  Object.defineProperty(Element.prototype, 'scrollHeight', { configurable: true, get: () => height })
  Object.defineProperty(Element.prototype, 'scrollTop', {
    configurable: true,
    get(this: Element) {
      return tops.get(this) ?? 0
    },
    set(this: Element, v: number) {
      tops.set(this, Math.max(0, Math.min(v, height - 800 > 0 ? height - 800 : 0)))
      this.dispatchEvent(new Event('scroll'))
    },
  })
  vi.useFakeTimers({ toFake: ['requestAnimationFrame', 'cancelAnimationFrame'] })
  try {
    await mount()
    expect(scroller()!.scrollTop).toBe(0)
    expect(useSidebarMemory.getState().scroll?.top).toBe(900)
    height = 5000
    await act(async () => void vi.advanceTimersByTime(100))
    expect(scroller()!.scrollTop).toBe(900)
    expect(useSidebarMemory.getState().scroll?.top).toBe(900)
  } finally {
    vi.useRealTimers()
  }
})

test('the offset belongs to its Space: another Space opens at the top', async () => {
  useSidebarMemory.setState({ scroll: { space: 'some-other-space', top: 500 } })
  await mount()
  expect(scroller()!.scrollTop).toBe(0)
  expect(useSidebarMemory.getState().scroll).toEqual({ space: 'some-other-space', top: 500 })
})

test('a subagent tree’s "Show more" is remembered per parent when asked, and is private when not', async () => {
  const agent = (id: string, parent: string): AgentInfo =>
    receiveComponent('method.agent.output.AgentInfo', { id, parent, depth: 1, name: id, agent: null, model: 'm', state: { state: 'idle' }, started_at: '2026-11-16T12:00:00Z', finished_at: null, last: '' })
  const kids = Array.from({ length: 8 }, (_, i) => agent(`k${i}`, 'root'))
  const byParent = new Map([['root', kids]])
  const tree = (remember: boolean) =>
    createElement(Branch, { parent: 'root', byParent, sessions: [], unit: 12, moreClass: 'more', remember, render: (r: AgentInfo) => createElement('div', { 'data-kid': r.id }) })
  const shown = async (remember: boolean, press: boolean) => {
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    await act(async () => root.render(tree(remember)))
    if (press) await click(host.querySelector<HTMLButtonElement>('button.more')!)
    const n = host.querySelectorAll('[data-kid]').length
    await act(async () => root.unmount())
    return n
  }
  const collapsed = await shown(true, false)
  expect(collapsed).toBeLessThan(8)
  expect(await shown(true, true)).toBe(8)
  expect(await shown(true, false)).toBe(8)
  useSidebarMemory.setState({ branches: [] })
  expect(await shown(false, true)).toBe(8)
  expect(await shown(false, false)).toBe(collapsed)
  expect(useSidebarMemory.getState().branches).toEqual([])
})
