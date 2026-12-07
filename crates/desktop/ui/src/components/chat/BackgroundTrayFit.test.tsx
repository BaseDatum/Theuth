// The tray drawer on a phone (390 × 844) with every section expanded and long reminders: it stays between the session
// header and the composer, scrolls inside, and its grey handle stays a tap away (design: `tray-fit.ts`).
import type * as Rpc from '@/lib/rpc'
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useAnimations } from '@/lib/animations'
import { usePanes } from '@/lib/panes'
import { receiveComponent } from '@/rpc/bindings/receive'
import { useSessions } from '@/store/sessions'
import { BackgroundArea } from './BackgroundArea'

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => vi.fn(),
  useRouter: () => undefined,
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/components/ui/sidebar', () => ({ useSidebar: () => ({ isMobile: true }) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('@/lib/popout', () => ({ POPOUT: null, canPopout: () => false, openPopout: vi.fn(async () => {}) }))
vi.mock('@/rpc/discovery', async (original) => ({ ...(await original<object>()), supports: () => true }))
const api = { list_sessions: vi.fn(async () => []), list_jobs: vi.fn(async () => []), list_terminals: vi.fn(async () => []), cancel_reminder: vi.fn(async () => {}), cell_state: vi.fn(async () => ({ cells: [], kernels: [] })) }
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const tick = () => new Promise<void>((resolve) => setTimeout(resolve, 0))
const run = (fn: () => unknown) => act(async () => { await fn(); await tick() })

const BAND = 844
const HEADER_BOTTOM = 91
/** Natural height of the opened stack: every section expanded, long reminders (taller than the room). */
const STACK = 900
const state = { room: 330, stack: STACK }
/** Every `scrollTop` the drawer's shell was given (jsdom does no scrolling). */
const scrolled: number[] = []

// jsdom has no layout: the chat column (under the header), the zero-height anchor on the dock's top edge, the stack's
// own height and the handle are placed here, as the phone's layout does.
const rect = (top: number, height: number, width = 390) => ({ x: 0, y: top, top, bottom: top + height, left: 0, right: width, width, height, toJSON: () => ({}) }) as DOMRect
const realRect = Element.prototype.getBoundingClientRect
const realOffset = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight')
function layout(this: Element) {
  if (this.hasAttribute('data-test-column')) return rect(HEADER_BOTTOM, BAND - HEADER_BOTTOM)
  if (this.hasAttribute('data-tray-anchor')) return rect(HEADER_BOTTOM + state.room, 0)
  if (this.matches('[data-dash-row] button[aria-expanded]')) return rect(HEADER_BOTTOM + state.room, 44, 80)
  if (this.id.startsWith('background-')) return rect(HEADER_BOTTOM + state.room - Math.min(state.stack, 500), Math.min(state.stack, 500))
  return realRect.call(this)
}

const longReminder = (id: string) => ({ type: 'ReminderSet' as const, session: 's1', id, message: `Check whether the quarterly desk report build finished on the staging machine and post the summary table to the owner thread (${id}), three open risks first.`, set_at: Math.floor(Date.now() / 1000), fires_at: Math.floor(Date.now() / 1000) + 600, seconds: 600 })
const agent = (id: string) => receiveComponent('method.agent.output.AgentInfo', { id, parent: 's1', depth: 1, name: id, agent: null, model: 'm', state: { state: 'running' }, started_at: new Date().toISOString(), finished_at: null, last: '' })
function populate() {
  const st = useSessions.getState()
  st.ensure('s1')
  st.setChildren('s1', ['a', 'b', 'c'].map(agent))
  st.applyEvents([
    { type: 'TodoChanged', session: 's1', snapshot: { version: 1, source: 'native', items: [{ text: 'Draft the report', status: 'done', reason: null }] } },
    longReminder('r1'),
    longReminder('r2'),
    ...Array.from({ length: 31 }, (_, i) => ({ type: 'JobStarted' as const, session: 's1', id: `p${i}`, command: `zsh ${i}`, kind: 'pty' as const, call_id: `c${i}`, log: '/log', name: null, pty: true })),
  ])
  for (const card of ['subagents', 'reminders'] as const) st.setBackgroundExpanded('s1', card, true)
  st.setTodosExpanded('s1', true)
  st.setTodosShown('s1', true)
}

let unmount = async () => {}
let client: QueryClient
async function mount() {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  const tree = createElement('div', { 'data-test-column': '' }, createElement('div', { 'data-composer-dock': '' }, createElement(BackgroundArea, { session: 's1' })))
  await run(() => root.render(createElement(QueryClientProvider, { client, children: createElement(TooltipProvider, null, tree) })))
  unmount = () => run(() => root.unmount())
}
const shell = () => document.querySelector<HTMLElement>('[id^="background-"]')!
const handle = () => document.querySelector<HTMLButtonElement>('[data-dash-row] button[aria-expanded]')!
const pointer = (el: Element, type: string, x: number, y: number) => {
  const e = new window.MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, button: 0 })
  Object.defineProperties(e, { pointerType: { value: 'touch' }, pointerId: { value: 1 } })
  el.dispatchEvent(e)
}
const swipe = async (dx: number, dy: number) => {
  await run(() => pointer(handle(), 'pointerdown', 200, 500))
  await run(() => pointer(handle(), 'pointermove', 200 + dx / 2, 500 + dy / 2))
  await run(() => pointer(handle(), 'pointerup', 200 + dx, 500 + dy))
}

beforeEach(() => {
  vi.clearAllMocks()
  useSessions.setState({ sessions: {} })
  usePanes.setState({ focused: 's1', drag: null })
  useAnimations.setState({ enabled: false })
  Object.assign(window, { innerWidth: 390, innerHeight: BAND })
  document.documentElement.style.setProperty('--visible-band', `${BAND}px`)
  state.room = 330
  state.stack = STACK
  Element.prototype.getBoundingClientRect = layout
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { configurable: true, get(this: HTMLElement) { return this.classList.contains('horizon-stage') ? state.stack : 0 } })
  scrolled.length = 0
  Object.defineProperties(HTMLElement.prototype, {
    scrollHeight: { configurable: true, get(this: HTMLElement) { return this.id.startsWith('background-') ? state.stack : 0 } },
    scrollTop: { configurable: true, get: () => 0, set(this: HTMLElement, v: number) { if (this.id.startsWith('background-')) scrolled.push(v) } },
  })
  Object.assign(window.HTMLElement.prototype, { setPointerCapture() {}, releasePointerCapture() {}, hasPointerCapture: () => false })
})
afterEach(async () => {
  await unmount()
  client?.clear()
  document.body.innerHTML = ''
  Element.prototype.getBoundingClientRect = realRect
  if (realOffset) Object.defineProperty(HTMLElement.prototype, 'offsetHeight', realOffset)
})

test('every section expanded: the drawer stops under the header, scrolls inside, and the handle is a sibling outside the scroller', async () => {
  populate()
  await mount()
  const el = shell()
  const top = HEADER_BOTTOM + state.room + 20 - parseFloat(el.style.maxHeight)
  expect(el.style.maxHeight).toBe('342px')
  expect(top).toBeGreaterThanOrEqual(HEADER_BOTTOM)
  expect(el.className).toContain('overflow-y-auto')
  expect(el.className).toContain('overscroll-contain')
  expect(el.className).toContain('[-webkit-overflow-scrolling:touch]')
  expect(el.hasAttribute('data-capped')).toBe(true)
  const grab = handle()
  expect(el.contains(grab)).toBe(false)
  expect(grab.className).toContain('h-11')
  expect(grab.className).toContain('w-20')
  const r = grab.getBoundingClientRect()
  expect(r.height).toBeGreaterThanOrEqual(44)
  expect(r.top).toBeGreaterThanOrEqual(0)
  expect(r.bottom).toBeLessThanOrEqual(window.innerHeight)
})

test('capped drawer is an opaque surface on the composer fade colour, so no chat text shows between cards', async () => {
  populate()
  await mount()
  const cls = shell().className
  expect(cls).toContain('bg-[var(--composer-fade-color)]')
  expect(cls).toContain('pointer-events-auto')
})

test('a capped drawer opens at its bottom, the cards nearest the handle, so the last card is never the one under the cut', async () => {
  populate()
  await mount()
  expect(scrolled).toEqual([STACK])
})

test('a few items on a roomy pane: the cap is half the band as before, no scroll surface', async () => {
  state.room = 600
  state.stack = 120
  populate()
  await mount()
  expect(shell().style.maxHeight).toBe('422px')
  expect(shell().hasAttribute('data-capped')).toBe(false)
  expect(scrolled).toEqual([])
  expect(shell().className).not.toMatch(/(^|\s)bg-\[var\(--composer-fade-color\)\]/)
})

test('the handle: a tap closes the open drawer, a swipe down closes it and the click it ends with does not reopen it', async () => {
  populate()
  await mount()
  await run(() => handle().click())
  expect(document.querySelector('[id^="background-"]')).toBeNull()
  await run(() => handle().click())
  expect(shell()).not.toBeNull()
  await swipe(2, 40)
  expect(document.querySelector('[id^="background-"]')).toBeNull()
  expect(useSessions.getState().sessions.s1?.todosShown).toBe(false)
  await run(() => handle().click())
  expect(document.querySelector('[id^="background-"]')).toBeNull()
  // The next tap is a tap again.
  await run(() => handle().click())
  expect(shell()).not.toBeNull()
})

test('a short or sideways drag on the handle leaves the drawer open', async () => {
  populate()
  await mount()
  await swipe(0, 6)
  await swipe(60, 40)
  await swipe(0, -40)
  expect(shell()).not.toBeNull()
})
