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
  // The capped shell sits on the anchor (no overhang), so it is the room less the gap under the header, not 20px more.
  const top = HEADER_BOTTOM + state.room - parseFloat(el.style.maxHeight)
  expect(el.style.maxHeight).toBe('322px')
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

// The drawer's background, transparency and fade are the owner's design (2026-12-05) and are not part of this fix: the
// shell and stage class lists below are copied from bd/main (ec898f149), and no `bg-` class may appear on either.
const MAIN_SHELL = 'pointer-events-none absolute inset-x-0 -bottom-5 mx-auto w-full max-w-[768px] px-4 max-h-[calc(var(--visible-band,100dvh)/2)] overflow-y-auto'.split(' ')
const MAIN_STAGE = 'horizon-stage flex flex-col gap-1.5 pt-3 pb-6 [&>*]:pointer-events-auto [&>[data-tray-tiles]]:pointer-events-none [&>[data-tray-tiles]>*]:pointer-events-auto'.split(' ')
const SCROLL_ADDED = ['overscroll-contain', '[-webkit-overflow-scrolling:touch]']
const tokens = (el: Element) => el.className.split(/\s+/).filter(Boolean)
const stage = () => document.querySelector<HTMLElement>('.horizon-stage')!
const viewports = [['phone', 390], ['wide pane', 1100]] as const
const fits = [['capped', 330, STACK], ['uncapped', 600, 120]] as const

for (const [vp, width] of viewports) {
  for (const [fitName, room, stackH] of fits) {
    test(`${vp}, ${fitName}: the drawer paints no background and keeps bd/main's transparency and fade`, async () => {
      Object.assign(window, { innerWidth: width })
      state.room = room
      state.stack = stackH
      populate()
      await mount()
      const el = shell()
      expect(el.hasAttribute('data-capped')).toBe(fitName === 'capped')
      for (const root of [el, stage(), el.parentElement!]) {
        expect(tokens(root).filter((t) => /(^|:)bg-|composer-fade-color|backdrop|opacity|mask/.test(t))).toEqual([])
      }
      expect(el.getAttribute('style') ?? '').not.toMatch(/background|opacity|mask/)
      // The stage is bd/main's, token for token; only a capped one drops the 20px overhang's padding (`pb-6` -> `pb-1`).
      expect(tokens(stage()).sort()).toEqual((fitName === 'capped' ? MAIN_STAGE.map((t) => (t === 'pb-6' ? 'pb-1' : t)) : [...MAIN_STAGE]).sort())
      // The shell keeps every bd/main class except `pointer-events-none` and `-bottom-5`, which only a capped drawer swaps (below).
      for (const t of MAIN_SHELL) if (t !== 'pointer-events-none' && !(fitName === 'capped' && t === '-bottom-5')) expect(tokens(el)).toContain(t)
    })
  }
}

for (const [vp, width] of viewports) {
  test(`${vp}, uncapped: the shell and the gaps between cards stay pointer-events-none, as on bd/main, so taps reach the chat behind`, async () => {
    Object.assign(window, { innerWidth: width })
    state.room = 600
    state.stack = 120
    populate()
    await mount()
    const t = tokens(shell())
    expect(t).toContain('pointer-events-none')
    expect(t.filter((c) => /pointer-events-auto/.test(c))).toEqual([])
    expect(t.filter((c) => /clip-path/.test(c))).toEqual([])
    // Nothing but bd/main's classes and the scroll containment: bd/main's shell, byte for byte, with `-bottom-5` and no `bg-`.
    expect(t).toContain('-bottom-5')
    expect(t.filter((c) => /(^|:)bg-/.test(c))).toEqual([])
    expect(t.filter((c) => !MAIN_SHELL.includes(c) && !SCROLL_ADDED.includes(c))).toEqual([])
    expect(MAIN_SHELL.filter((c) => !t.includes(c))).toEqual([])
  })

  test(`${vp}, capped: the scrolling shell takes touch (pointer-events-auto) and sits on the line, with no background and no clip`, async () => {
    Object.assign(window, { innerWidth: width })
    populate()
    await mount()
    const t = tokens(shell())
    expect(t).toContain('pointer-events-auto')
    expect(t).not.toContain('pointer-events-none')
    // The overhang is gone (the shell's own scrolling edge cuts at the line): `bottom-0` for `-bottom-5`, nothing else changed.
    expect(t).toContain('bottom-0')
    expect(t).not.toContain('-bottom-5')
    expect(t.filter((c) => !MAIN_SHELL.includes(c) && !SCROLL_ADDED.includes(c))).toEqual(['bottom-0', 'pointer-events-auto'])
  })
}

// A backdrop root (the shell or any ancestor of the cards with one of these) makes the cards' `backdrop-filter: blur`
// blur nothing, so the chat text shows sharp through every card body. bd/main has none; the capped shell may not add one.
const BACKDROP_ROOT_CLASS = /clip-path|clip:|(^|:|\[)(filter|backdrop|mask|blur|drop-shadow|grayscale|brightness|contrast|saturate|sepia|invert|hue-rotate)|will-change|(^|:)opacity|\[(filter|mask|opacity|will-change|clip-path|backdrop-filter):|(^|:)(transform|scale|rotate|translate)/
const BACKDROP_ROOT_STYLE = /clip-path|filter|mask|opacity|will-change|transform/

for (const [fitName, room, stackH] of fits) {
  test(`${fitName}: the shell and every ancestor up to the anchor create no backdrop root, so the cards keep their blur`, async () => {
    state.room = room
    state.stack = stackH
    populate()
    await mount()
    const el = shell()
    expect(el.hasAttribute('data-capped')).toBe(fitName === 'capped')
    const chain: Element[] = []
    for (let n: Element | null = el; n; n = n.parentElement) {
      chain.push(n)
      if (n.hasAttribute('data-tray-anchor')) break
    }
    expect(chain.at(-1)!.hasAttribute('data-tray-anchor')).toBe(true)
    expect(chain.length).toBeGreaterThanOrEqual(2)
    for (const node of chain) {
      expect(tokens(node).filter((t) => BACKDROP_ROOT_CLASS.test(t))).toEqual([])
      expect(node.getAttribute('style') ?? '').not.toMatch(BACKDROP_ROOT_STYLE)
    }
    // The stage hosts the cards; it is no backdrop root either.
    expect(tokens(stage()).filter((t) => BACKDROP_ROOT_CLASS.test(t))).toEqual([])
  })
}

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
