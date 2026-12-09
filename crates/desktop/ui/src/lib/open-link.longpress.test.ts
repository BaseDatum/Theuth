// A touch long-press on a link the setting routes to the tile offers "Open in system browser", wherever the link is drawn:
// the router (`installLinks`) catches it for any `<a href="https://…">` (a read-only note, a markdown preview, a card);
// the chat's own links (`LinkMenu`) keep their Radix menu. A tap still routes, a long-press never also navigates.
import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { Streamdown } from 'streamdown'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { CitationLink } from '@/components/chat/Citations'
import { LinkMenuHost } from '@/components/chat/LinkMenu'
import { JsonRenderFence } from '@/components/chat/surface/JsonRenderFence'
import { useLinkMenu } from '@/lib/link-longpress'
import { useLinkSettings } from '@/lib/link-settings'
import { installLinks } from '@/lib/open-link'
import { openTile, tileId } from '@/lib/open-link-tile'
import { usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { useWebViews } from '@/lib/web-views'

const env = vi.hoisted(() => ({ system: [] as string[] }))
vi.mock('@/lib/platform', async (original) => ({
  ...(await original<object>()),
  container: () => 'macos',
  isDesktop: () => true,
  openSystem: (href: string) => void env.system.push(href),
  openSystemStrict: async (href: string) => void env.system.push(href),
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useRouter: () => undefined, useNavigate: () => () => undefined }))
vi.mock('@/components/notebooks/NotebookContext', () => ({ useNotebookChat: () => null }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { message: vi.fn(), error: vi.fn() }) }))

const URL_A = 'https://example.com/docs'
const id = tileId('s1', 'https://example.com')
const LABEL = 'Open in system browser'
let off: () => void
let root: ReturnType<typeof createRoot>

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  env.system = []
  useWebViews.setState({ views: {}, front: null })
  useLinkMenu.getState().hide()
  useLinkSettings.getState().setInTile(true)
  tiling(['s1'])
  usePanes.setState({ focused: 's1' })
  off = installLinks(openTile)
})
afterEach(() => {
  act(() => root?.unmount())
  off()
  untile()
  vi.useRealTimers()
  document.body.innerHTML = ''
})

const mount = async (node: ReactNode) => {
  const host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, h('div', null, node, h(LinkMenuHost)))))
  return host
}

type Touch = { pointerType?: string; clientX?: number; clientY?: number }
/** jsdom has no `PointerEvent`: a mouse event carrying the pointer fields the router reads. */
const touch = (type: string, init: Touch = {}) => {
  const { pointerType = 'touch', ...at } = init
  const e = new MouseEvent(type, { bubbles: true, cancelable: true, clientX: 120, clientY: 300, ...at })
  return Object.defineProperties(e, { pointerType: { value: pointerType }, isPrimary: { value: true }, pointerId: { value: 7 } })
}
const fire = (el: Element, e: Event) => act(async () => void el.dispatchEvent(e))
/** Finger down, held `ms`, then lifted; `press` adds the click the browser raises after the release. */
async function hold(el: Element, ms: number, init: Touch = {}) {
  await fire(el, touch('pointerdown', init))
  await act(async () => void vi.advanceTimersByTime(ms))
  await fire(el, touch('pointerup', init))
}
async function press(el: Element, ms: number, init: Touch = {}) {
  await hold(el, ms, init)
  const click = new MouseEvent('click', { bubbles: true, cancelable: true })
  await fire(el, click)
  return click
}
const items = () => [...document.body.querySelectorAll('[role="menuitem"]')].filter((e) => e.textContent === LABEL)
const tile = () => Object.keys(useWebViews.getState().views)

/** The contract every routed surface shares. */
async function offersSystemBrowser(link: () => Element) {
  const click = await press(link(), 600)
  // Held past the long-press: the menu is up at the finger, and the release did not navigate.
  expect(items()).toHaveLength(1)
  expect(useLinkMenu.getState().press).toEqual({ href: URL_A, x: 120, y: 300 })
  expect(click.defaultPrevented).toBe(true)
  expect(tile()).toEqual([])
  expect(env.system).toEqual([])
  // Choosing it is the system opener, never the tile.
  await act(async () => void (items()[0] as HTMLElement).click())
  expect(env.system).toEqual([URL_A])
  expect(tile()).toEqual([])
  await vi.waitFor(() => expect(items()).toHaveLength(0))
  // A tap on the same link afterwards still routes to the tile.
  env.system = []
  const tap = await press(link(), 80)
  expect(items()).toHaveLength(0)
  expect(tap.defaultPrevented).toBe(true)
  expect(tile()).toEqual([id])
  expect(env.system).toEqual([])
}

const NOTE = `<div class="bn-editor" contenteditable="false"><p>see <a href="${URL_A}" target="_blank" rel="noopener noreferrer">docs</a></p></div>`

test('a note link (a read-only editor): long-press offers the system browser; a tap opens the tile', async () => {
  const host = await mount(h('div', { dangerouslySetInnerHTML: { __html: NOTE } }))
  await offersSystemBrowser(() => host.querySelector('a')!)
})

test('a markdown link (Streamdown, no component of ours): long-press offers the system browser; a tap opens the tile', async () => {
  const host = await mount(h(Streamdown, { mode: 'static', linkSafety: { enabled: false } }, `[docs](${URL_A})`))
  await vi.waitFor(() => expect(host.querySelector('a')).not.toBeNull())
  await offersSystemBrowser(() => host.querySelector('a')!)
})

test('a card link (LinkList): long-press offers the system browser; a tap opens the tile', async () => {
  const code = JSON.stringify({ root: 'x', elements: { x: { type: 'LinkList', props: { items: [{ title: 'Docs', url: URL_A }] } } } })
  const host = await mount(h(JsonRenderFence, { code, isIncomplete: false, language: 'json-render' }))
  await offersSystemBrowser(() => host.querySelector('a[href]')!)
})

test('a chat message link keeps its own menu (LinkMenu): long-press shows it once, not two', async () => {
  const host = await mount(h(CitationLink, { href: URL_A, children: 'docs' }))
  const a = host.querySelector('a')!
  expect(a.hasAttribute('data-link-menu')).toBe(true)
  await fire(a, touch('pointerdown'))
  await act(async () => void vi.advanceTimersByTime(800))
  await vi.waitFor(() => expect(items()).toHaveLength(1))
  expect(useLinkMenu.getState().press).toBeNull()
  await act(async () => void (items()[0] as HTMLElement).click())
  expect(env.system).toEqual([URL_A])
})

test('no menu: setting off, a mouse press, a short hold, a drag, editable text, an in-app or non-http address', async () => {
  const host = await mount(
    h('div', {
      dangerouslySetInnerHTML: {
        __html: `<a id="a" href="${URL_A}" target="_blank">a</a><div contenteditable="true"><a id="e" href="${URL_A}" target="_blank">e</a></div><a id="m" href="mailto:a@example.com">m</a><a id="t" href="theuth://notes/n1">t</a><a id="s" href="/c/s2">s</a>`,
      },
    }),
  )
  const q = (sel: string) => host.querySelector(sel)!
  const none = () => expect(items()).toHaveLength(0)
  await hold(q('#a'), 300)
  await hold(q('#a'), 600, { pointerType: 'mouse' })
  for (const sel of ['#e', '#m', '#t', '#s']) await hold(q(sel), 600)
  none()
  // Dragged more than the slop while held: a scroll, not a press.
  await fire(q('#a'), touch('pointerdown'))
  await fire(q('#a'), touch('pointermove', { clientX: 120, clientY: 340 }))
  await act(async () => void vi.advanceTimersByTime(700))
  none()
  await fire(q('#a'), touch('pointerup'))
  useLinkSettings.getState().setInTile(false)
  await hold(q('#a'), 600)
  none()
})

test('a mouse right-click and ⌘-click are not the router\'s: no menu from it, the click is not swallowed', async () => {
  const host = await mount(h('div', { dangerouslySetInnerHTML: { __html: `<a href="${URL_A}" target="_blank">a</a>` } }))
  const a = host.querySelector('a')!
  await fire(a, new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2 }))
  expect(items()).toHaveLength(0)
  const meta = new MouseEvent('click', { bubbles: true, cancelable: true, metaKey: true })
  await fire(a, meta)
  expect(meta.defaultPrevented).toBe(false)
  expect(tile()).toEqual([])
})
