// "Open links in theuth's browser" at the places a link is clicked: a chat message, a note, an attention packet, a
// LinkList card, a deck or app `@OpenUrl`. On: a tile opens and the system opener is not called. Off: the system opener,
// as before. ⌘/Ctrl-click and middle-click: always the system browser. A sign-in stays system whatever the setting.
import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { PacketMarkdown } from '@/components/attention/PacketMarkdown'
import { CitationLink } from '@/components/chat/Citations'
import { JsonRenderFence } from '@/components/chat/surface/JsonRenderFence'
import { handleDeckOpenUIAction } from '@/components/decks/deck-openui-library'
import { ssoDeps } from '@/components/library/secrets/sso'
import { SnapshotMarkdownPreview } from '@/components/notes/NotePage'
import { installLinks } from '@/lib/open-link'
import { openTile, tileId } from '@/lib/open-link-tile'
import { useLinkSettings } from '@/lib/link-settings'
import { usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { useWebViews } from '@/lib/web-views'
import type { Api } from '@/rpc/bindings/client'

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
let off: () => void
let root: ReturnType<typeof createRoot>

beforeEach(() => {
  env.system = []
  useWebViews.setState({ views: {}, front: null })
  useLinkSettings.getState().setInTile(false)
  tiling(['s1'])
  usePanes.setState({ focused: 's1' })
  off = installLinks(openTile)
})
afterEach(() => {
  act(() => root?.unmount())
  off()
  untile()
  document.body.innerHTML = ''
})

const mount = async (node: ReactNode) => {
  const host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, node)))
  return host
}
const click = async (el: Element, init: MouseEventInit = {}, type = 'click') => {
  await act(async () => void el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, ...init })))
}
const tile = () => Object.keys(useWebViews.getState().views)

/** One click; whether the page's default (a `_blank` navigation) was prevented, i.e. something handled it. */
const press = async (el: Element, init: MouseEventInit = {}) => {
  const e = new MouseEvent('click', { bubbles: true, cancelable: true, ...init })
  await act(async () => void el.dispatchEvent(e))
  return e.defaultPrevented
}

/**
 * The click behaviour every site shares. Off: the system opener once (a link component), or nothing of ours (`anchor`:
 * a bare `_blank` anchor, left to the shell as before). On: a tile, no system call; ⌘/Ctrl-click: the system browser
 * (`anchor`: left to the shell the same way).
 */
async function behaves(link: () => Element, kind: 'system' | 'anchor' = 'system') {
  const mine = kind === 'system'
  expect(await press(link())).toBe(mine)
  expect(env.system).toEqual(mine ? [URL_A] : [])
  expect(tile()).toEqual([])

  useLinkSettings.getState().setInTile(true)
  env.system = []
  expect(await press(link(), { metaKey: true })).toBe(mine)
  expect(await press(link(), { ctrlKey: true })).toBe(mine)
  expect(env.system).toEqual(mine ? [URL_A, URL_A] : [])
  expect(tile()).toEqual([])

  env.system = []
  expect(await press(link())).toBe(true)
  expect(env.system).toEqual([])
  expect(tile()).toEqual([id])
  expect(useWebViews.getState().views[id]).toMatchObject({ session: 's1', url: URL_A })
}

test('a chat message link: tile when on; ⌘/Ctrl-click and middle-click the system browser', async () => {
  const host = await mount(h(CitationLink, { href: URL_A, children: 'docs' }))
  const a = () => host.querySelector('a')!
  await behaves(a)
  // Middle-click fires no `click`: the aux click goes to the system browser even while the tile is on.
  tile().forEach((t) => useWebViews.getState().close(t))
  env.system = []
  await click(a(), { button: 1 }, 'auxclick')
  expect(env.system).toEqual([URL_A])
  expect(tile()).toEqual([])
})

test('a chat link offers Open in system browser on a long-press or right-click, only while the setting is on', async () => {
  useLinkSettings.getState().setInTile(true)
  const host = await mount(h(CitationLink, { href: URL_A, children: 'docs' }))
  await click(host.querySelector('a')!, { button: 2, clientX: 4, clientY: 4 }, 'contextmenu')
  const item = [...document.body.querySelectorAll('[role="menuitem"]')].find((e) => e.textContent === 'Open in system browser')
  expect(item).toBeTruthy()
  await act(async () => void (item as HTMLElement).click())
  expect(env.system).toEqual([URL_A])
  expect(tile()).toEqual([])
})

test('a note (a snapshot preview of its markdown): tile when on, the system browser otherwise', async () => {
  const host = await mount(h(SnapshotMarkdownPreview, { text: `[docs](${URL_A})` }))
  await vi.waitFor(() => expect(host.querySelector('a')).not.toBeNull())
  await behaves(() => host.querySelector('a')!)
})

test('an attention packet summary: tile when on, the system browser otherwise', async () => {
  const host = await mount(h(PacketMarkdown, { text: `[docs](${URL_A})` }))
  await vi.waitFor(() => expect(host.querySelector('a')).not.toBeNull())
  await behaves(() => host.querySelector('a')!)
})

test('a LinkList card: tile when on, the system browser otherwise', async () => {
  const code = JSON.stringify({ root: 'x', elements: { x: { type: 'LinkList', props: { items: [{ title: 'Docs', url: URL_A }] } } } })
  const host = await mount(h(JsonRenderFence, { code, isIncomplete: false, language: 'json-render' }))
  await behaves(() => host.querySelector('a[href]')!, 'anchor')
})

test('a deck @OpenUrl opens through the router: tile when on, system otherwise', () => {
  const open = () => handleDeckOpenUIAction({ type: 'open_url', params: { url: URL_A }, humanFriendlyMessage: '' })
  expect(open()).toBe(true)
  expect(env.system).toEqual([URL_A])
  useLinkSettings.getState().setInTile(true)
  expect(open()).toBe(true)
  expect(env.system).toEqual([URL_A])
  expect(tile()).toEqual([id])
})

test('a sign-in stays in the system browser with the setting on (OAuth has its own setting)', () => {
  useLinkSettings.getState().setInTile(true)
  ssoDeps({} as Api).open('https://sso.example.com/authorize?state=1')
  expect(env.system).toEqual(['https://sso.example.com/authorize?state=1'])
  expect(tile()).toEqual([])
})
