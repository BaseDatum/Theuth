import '../components/settings/test-dom'
import { createHash } from 'node:crypto'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useLinkSettings } from '@/lib/link-settings'
import { installLinks, openLink, openUrlAction, wantsSystem } from '@/lib/open-link'
import { openDeepLink } from '@/lib/open-deep-link'
import { openTile, tileId } from '@/lib/open-link-tile'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { tileId as genericTileId } from '@/lib/tiles'
import { registerPhoneHost } from '@/lib/web-arrival'
import { useWebViews, webLeaf } from '@/lib/web-views'

// The router on a desktop shell (or an iPhone): `openSystem*` records what reached the OS browser; `invoke` is the shell.
const env = vi.hoisted(() => ({ container: 'macos', system: [] as string[], shell: [] as string[] }))
vi.mock('@/lib/platform', async (original) => ({
  ...(await original<object>()),
  container: () => env.container,
  isDesktop: () => env.container === 'macos',
  openSystem: (href: string) => void env.system.push(href),
  openSystemStrict: async (href: string) => void env.system.push(href),
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async (cmd: string) => void env.shell.push(cmd)) }))

let uninstall = () => {}
const URL_A = 'https://example.com/docs/a'
const ORIGIN_A = 'https://example.com'
const phone = (on: boolean) => {
  window.matchMedia = () => ({ matches: on, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList
}

beforeEach(() => {
  env.container = 'macos'
  env.system = []
  env.shell = []
  phone(false)
  useWebViews.setState({ views: {}, front: null })
  useLinkSettings.getState().setInTile(false)
  tiling(['s1'])
  usePanes.setState({ focused: 's1' })
  uninstall = installLinks(openTile, openDeepLink)
})
afterEach(() => {
  uninstall()
  untile()
  document.body.innerHTML = ''
})

const views = () => Object.values(useWebViews.getState().views)

test('the setting defaults off and persists in this device\'s localStorage', async () => {
  localStorage.removeItem('open-links-in-tile')
  vi.resetModules()
  const fresh = await import('@/lib/link-settings')
  expect(fresh.useLinkSettings.getState().inTile).toBe(false)
  fresh.useLinkSettings.getState().setInTile(true)
  expect(localStorage.getItem('open-links-in-tile')).toBe('true')
  vi.resetModules()
  expect((await import('@/lib/link-settings')).useLinkSettings.getState().inTile).toBe(true)
  fresh.useLinkSettings.getState().setInTile(false)
  expect(localStorage.getItem('open-links-in-tile')).toBe('false')
})

test('off: an http(s) link goes to the system browser, exactly as before, and no tile opens', async () => {
  await openLink(URL_A)
  expect(env.system).toEqual([URL_A])
  expect(views()).toEqual([])
})

test('on: an http(s) link opens a tile beside the chat in the engine\'s id shape, and the system opener is not called', async () => {
  useLinkSettings.getState().setInTile(true)
  await openLink(URL_A)
  expect(env.system).toEqual([])
  const id = tileId('s1', ORIGIN_A)
  expect(id).toBe(createHash('sha256').update(`s1\n${ORIGIN_A}`).digest('hex').slice(0, 16))
  expect(useWebViews.getState().views[id]).toMatchObject({ id, session: 's1', url: URL_A, title: 'example.com' })
  expect(usePanes.getState().leaves).toEqual(['s1', webLeaf(id)])
})

test('on: a second link to the same origin navigates the open tile instead of opening another', async () => {
  useLinkSettings.getState().setInTile(true)
  await openLink(URL_A)
  await openLink('https://example.com/other?x=1')
  expect(views()).toHaveLength(1)
  expect(views()[0]).toMatchObject({ url: 'https://example.com/other?x=1' })
  expect(usePanes.getState().leaves.filter((l) => l.startsWith('web:'))).toHaveLength(1)
  await vi.waitFor(() => expect(env.shell).toContain('web_view_navigate'))
  await openLink('https://other.example.org/')
  expect(views()).toHaveLength(2)
  expect(env.system).toEqual([])
})

test('on: ⌘-click, Ctrl-click, middle-click and forceSystem go to the system browser', async () => {
  useLinkSettings.getState().setInTile(true)
  await openLink(URL_A, { event: { metaKey: true } })
  await openLink(URL_A, { event: { ctrlKey: true } })
  await openLink(URL_A, { event: { button: 1 } })
  await openLink(URL_A, { forceSystem: true })
  expect(env.system).toEqual([URL_A, URL_A, URL_A, URL_A])
  expect(views()).toEqual([])
  expect(wantsSystem({ button: 0 })).toBe(false)
  expect(wantsSystem(undefined)).toBe(false)
})

test('on, in a window without the tile half (a pop-out): the system browser', async () => {
  useLinkSettings.getState().setInTile(true)
  uninstall()
  await openLink(URL_A)
  expect(env.system).toEqual([URL_A])
  expect(views()).toEqual([])
})

test('on: theuth://, file:// and mailto: addresses are never sent to the tile', async () => {
  useLinkSettings.getState().setInTile(true)
  for (const href of ['theuth://notes/n1', 'file:///tmp/a.txt', 'mailto:a@example.com']) await openLink(href)
  expect(env.system).toEqual(['theuth://notes/n1', 'file:///tmp/a.txt', 'mailto:a@example.com'])
  expect(views()).toEqual([])
})

test('on: with no chat on screen to hold a tile (another page), or no native web views (a browser), the system browser opens', async () => {
  useLinkSettings.getState().setInTile(true)
  untile()
  await openLink(URL_A)
  tiling(['s1'])
  usePanes.setState({ focused: 's1' })
  env.container = 'web'
  await openLink(URL_A)
  expect(env.system).toEqual([URL_A, URL_A])
  expect(views()).toEqual([])
})

test('on, on a phone: the link opens full screen through the phone web view, never the pill; off a chat page it is the system browser', async () => {
  env.container = 'ios'
  phone(true)
  useLinkSettings.getState().setInTile(true)
  await openLink(URL_A)
  expect(env.system).toEqual([URL_A])
  const off = registerPhoneHost()
  await openLink(URL_A)
  const id = tileId('s1', ORIGIN_A)
  expect(useWebViews.getState().front).toBe(id)
  expect(useWebViews.getState().views[id]).toMatchObject({ session: 's1', minimised: false })
  expect(env.system).toEqual([URL_A])
  off()
})

test('openUrlAction (an app, fence or plugin @OpenUrl): http(s) opens through the router, deep links open in a pane beside the current one, any other scheme is refused', () => {
  expect(openUrlAction('javascript:alert(1)')).toBe(false)
  expect(openUrlAction('theuth://quit')).toBe(false)
  expect(openUrlAction('/does-not-exist')).toBe(false)
  expect(openUrlAction(undefined)).toBe(false)
  expect(env.system).toEqual([])
  useLinkSettings.getState().setInTile(true)
  expect(openUrlAction(URL_A)).toBe(true)
  expect(views()).toHaveLength(1)
  expect(env.system).toEqual([])
  useLinkSettings.getState().setInTile(false)
  expect(openUrlAction(URL_A)).toBe(true)
  expect(env.system).toEqual([URL_A])

  // Deep links (both `theuth://...` and `/...`) open in a pane beside the current chat without hitting the system browser.
  env.system = []
  expect(openUrlAction('/tasks/t-42')).toBe(true)
  expect(openUrlAction('theuth://c/s2')).toBe(true)
  expect(openUrlAction('theuth://decks/dk-1#sec-1')).toBe(true)
  expect(env.system).toEqual([])
  expect(usePanes.getState().leaves).toContain(tileLeaf(genericTileId('view', '', '/tasks/t-42')))
  expect(usePanes.getState().leaves).toContain('s2')
  expect(usePanes.getState().leaves).toContain(tileLeaf(genericTileId('view', '', '/decks/dk-1#sec-1')))
})

test('a strict system open reports the OS refusal', async () => {
  await expect(openLink('x-apple.systempreferences:com.apple.preference.security', { forceSystem: true, strict: true })).resolves.toBeUndefined()
  expect(env.system).toEqual(['x-apple.systempreferences:com.apple.preference.security'])
})

test('plain _blank anchors (LinkList, a scraped source, a read-only note) open the tile when on; off, a modifier, a handled click or editable text leave them alone', () => {
  const anchors = () => {
    const host = document.body.appendChild(document.createElement('div'))
    host.innerHTML = `<a id="a" href="${URL_A}" target="_blank">x</a><div contenteditable="true"><a id="e" href="${URL_A}" target="_blank">e</a></div><a id="s" href="/c/s2" target="_blank">s</a>`
    return host
  }
  const click = (host: Element, id: string, init: MouseEventInit = {}) => {
    const e = new MouseEvent('click', { bubbles: true, cancelable: true, ...init })
    host.querySelector(`#${id}`)!.dispatchEvent(e)
    return e.defaultPrevented
  }
  const host = anchors()
  expect(click(host, 'a')).toBe(false)
  expect(views()).toEqual([])
  useLinkSettings.getState().setInTile(true)
  expect(click(host, 'a', { metaKey: true })).toBe(false)
  expect(click(host, 'a', { ctrlKey: true })).toBe(false)
  expect(click(host, 'e')).toBe(false)
  expect(click(host, 's')).toBe(false)
  // A component that handled the click itself (it called `preventDefault`) is not handled twice.
  host.addEventListener('click', (e) => e.preventDefault())
  expect(click(host, 'a')).toBe(true)
  expect(views()).toEqual([])
  expect(env.system).toEqual([])
  expect(click(anchors(), 'a')).toBe(true)
  expect(views()).toHaveLength(1)
  expect(env.system).toEqual([])
})
