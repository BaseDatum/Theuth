// OAuth sign-in tile lifecycle, UI (desktop & iOS), and real `makeApi` wire tests for `oauth_cancel` and `oauth_tile_report`.
import '../components/settings/test-dom'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { OauthTileHost } from '@/components/oauth/OauthTileHost'
import { WebFrame } from '@/components/chat/WebFrame'
import { SidebarProvider } from '@/components/ui/sidebar'
import {
  SIGNED_IN_CLOSE_MS,
  bindOauthTileConnection,
  detectOauthRefusal,
  handleOauthTileEvent,
  isOauthWebView,
  oauthTileTitle,
  reportOauthTileState,
  resetOauthTiles,
  useOauthTiles,
} from '@/lib/oauth-tile'
import { closeWeb, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { useWebViews, webLeaf } from '@/lib/web-views'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { createConnection } from '@/store/connection'
import { useNotices } from '@/store/notices'

const native = vi.hoisted(() => ({
  has: true,
  held: new Set<string>(),
  pageText: '',
  attach: vi.fn(async (id: string) => {
    native.held.add(id)
  }),
  bounds: vi.fn(async () => {}),
  reframe: vi.fn(async () => {}),
  visible: vi.fn(async () => {}),
  detach: vi.fn(async () => {}),
  navigate: vi.fn(async () => {}),
  reload: vi.fn(async () => {}),
  history: vi.fn(async () => {}),
  close: vi.fn(async (id: string) => {
    native.held.delete(id)
  }),
  onState: vi.fn(async () => () => {}),
  onClosed: vi.fn(async () => () => {}),
  viewCall: vi.fn(async () => native.pageText),
}))

vi.mock('@/lib/web-view-native', () => ({
  nativeWebViews: () => native.has,
  webLabel: (id: string) => `web-${id}`,
  labelId: (label: string) => label.replace(/^web-/, ''),
  viewportHeight: () => 844,
  holds: (id: string) => native.held.has(id),
  attach: native.attach,
  bounds: native.bounds,
  reframe: native.reframe,
  visible: native.visible,
  detach: native.detach,
  navigate: native.navigate,
  reload: native.reload,
  history: native.history,
  close: native.close,
  onState: native.onState,
  onClosed: native.onClosed,
  viewCall: native.viewCall,
}))

type Call = { method: string; params: unknown[] }

const wire = <T>(v: unknown): T => JSON.parse(JSON.stringify(v))

function mockMatchMedia(mobile: boolean): void {
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: () => ({
      matches: mobile,
      media: '(max-width: 767px)',
      onchange: null,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
      dispatchEvent: () => false,
    }),
  })
}

function connectWire() {
  const calls: Call[] = []
  const transport = {
    async call<T>(method: string, params: unknown[]): Promise<T> {
      calls.push({ method, params })
      if (method === 'oauth_cancel' || method === 'oauth_tile_report') {
        return wire<T>(true)
      }
      throw new Error(`unexpected ${method}`)
    },
  }
  const conn = createConnection()
  conn.setState({ state: 'open', api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
  const unbind = bindOauthTileConnection(conn)
  return { calls, conn, unbind }
}

const FLOW = 'oauth-0123456789ab'
const AUTH_URL = 'https://accounts.example.com/oauth2/authorize?client_id=theuth&state=abc'

let unbindConn = () => {}

beforeEach(() => {
  vi.useRealTimers()
  mockMatchMedia(false)
  native.has = true
  native.pageText = ''
  native.held.clear()
  for (const f of Object.values(native)) if (typeof f === 'function') f.mockClear()
  untile()
  resetOauthTiles()
  useWebViews.setState({ views: {}, front: null })
  useNotices.setState({ current: null, history: [], unreadErrors: 0 })
})

afterEach(() => {
  unbindConn()
  unbindConn = () => {}
  resetOauthTiles()
  untile()
  document.body.innerHTML = ''
  vi.useRealTimers()
})

const mount = async (node: ReactNode) => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(SidebarProvider, null, node)))
  return { host, root }
}

test('desktop open places a show_web tile labelled "Sign in to <host>" with Cancel; Cancel sends oauth_cancel with exact wire params', async () => {
  const { calls, unbind } = connectWire()
  unbindConn = unbind
  tiling(['s1'])

  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'anthropic', url: AUTH_URL, phase: 'open' })

  expect(usePanes.getState().leaves).toContain(webLeaf(FLOW))
  expect(useWebViews.getState().views[FLOW]?.title).toBe('Sign in to accounts.example.com')

  const { host, root } = await mount(h(WebFrame, { id: FLOW, onClose: () => closeWeb(FLOW) }))
  expect(host.querySelector('[data-oauth-title]')?.textContent).toBe('Sign in to accounts.example.com')
  const cancelBtn = [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Cancel')!
  expect(cancelBtn).toBeDefined()

  await act(async () => cancelBtn.click())
  expect(calls).toEqual([{ method: 'oauth_cancel', params: [FLOW] }])
  expect(useOauthTiles.getState().flows[FLOW]).toBeUndefined()
  expect(useWebViews.getState().views[FLOW]).toBeUndefined()

  act(() => root.unmount())
})

test('closing the sign-in tile sends oauth_tile_report { kind: "closed" } with exact wire params', async () => {
  const { calls, unbind } = connectWire()
  unbindConn = unbind

  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'linear', url: AUTH_URL, phase: 'open' })
  const { host, root } = await mount(h(OauthTileHost))
  expect(host.querySelector('[data-oauth-tile]')?.getAttribute('aria-label')).toBe('Sign in to accounts.example.com')

  const closeBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Close pane"]')!
  await act(async () => closeBtn.click())

  expect(calls).toEqual([{ method: 'oauth_tile_report', params: [FLOW, { kind: 'closed' }] }])
  expect(useOauthTiles.getState().flows[FLOW]).toBeUndefined()
  expect(host.querySelector('[data-oauth-tile]')).toBeNull()

  act(() => root.unmount())
})

test('refusal detection spots URL, title, and page-body disallowed_useragent and sends exact oauth_tile_report wire params', async () => {
  expect(detectOauthRefusal('https://accounts.google.com/o/oauth2?error=disallowed_useragent', '')).toContain('disallowed_useragent')
  expect(detectOauthRefusal('https://accounts.google.com/signin/rejected', '')).toContain('Google refused')
  expect(detectOauthRefusal('https://id.example/err', "Couldn't sign you in")).toContain('Google refused')
  expect(detectOauthRefusal('https://id.example/err', 'Unsupported browser')).toContain('does not support')
  expect(detectOauthRefusal('https://id.example/ok', 'Sign in', 'Error 403: disallowed_useragent')).toContain('disallowed_useragent')
  expect(oauthTileTitle('https://github.com/login/oauth/authorize', 'github')).toBe('Sign in to github.com')

  // 1) Normal page sends `{ kind: 'page', url, title }`, then body-text refusal sends `{ kind: 'refused', reason }`.
  const { calls, unbind } = connectWire()
  unbindConn = unbind
  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'google', url: AUTH_URL, phase: 'open' })
  native.held.add(FLOW)
  native.pageText = 'Access blocked: Error 403: disallowed_useragent'

  await reportOauthTileState(FLOW, 'https://accounts.google.com/v3/signin', 'Sign in - Google Accounts', false)
  expect(calls).toEqual([
    {
      method: 'oauth_tile_report',
      params: [FLOW, { kind: 'page', url: 'https://accounts.google.com/v3/signin', title: 'Sign in - Google Accounts' }],
    },
    {
      method: 'oauth_tile_report',
      params: [FLOW, { kind: 'refused', reason: 'the identity provider refused the embedded browser (disallowed_useragent)' }],
    },
  ])

  // 2) URL refusal directly reports `{ kind: 'refused', reason }` once without sending `{ kind: 'page' }`.
  const flow2 = 'oauth-fedcba987654'
  calls.length = 0
  handleOauthTileEvent({ type: 'OauthTile', flow: flow2, label: 'google', url: AUTH_URL, phase: 'open' })
  await reportOauthTileState(flow2, 'https://accounts.google.com/o/oauth2/v2/auth?error=disallowed_useragent', 'Error 403', false)
  await reportOauthTileState(flow2, 'https://accounts.google.com/signin/rejected', 'Rejected', false)
  expect(calls).toEqual([
    {
      method: 'oauth_tile_report',
      params: [flow2, { kind: 'refused', reason: 'the identity provider refused the embedded browser (disallowed_useragent)' }],
    },
  ])
  expect(isOauthWebView({ id: flow2, call_id: `oauth:${flow2}` })).toBe(true)
  expect(isOauthWebView({ id: '0123456789abcdef', call_id: 'call-1' })).toBe(false)
})

test('fallback event closes the tile without sending closed and shows the engine one-line fallback notice', async () => {
  const { calls, unbind } = connectWire()
  unbindConn = unbind

  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'google', url: AUTH_URL, phase: 'open' })
  const { host, root } = await mount(h(OauthTileHost))
  expect(host.querySelector('[data-oauth-tile]')).not.toBeNull()

  const notice = 'google: the identity provider refused the embedded browser (disallowed_useragent); opened the sign-in in your browser instead'
  await act(async () => {
    handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'google', url: AUTH_URL, phase: 'fallback', notice })
  })

  expect(calls).toEqual([])
  expect(host.querySelector('[data-oauth-tile]')).toBeNull()
  expect(host.querySelector('[data-oauth-fallback-notice]')?.textContent).toContain(notice)
  expect(useNotices.getState().current?.text).toBe(notice)

  act(() => root.unmount())
})

test('signed_in shows "Signed in" and auto-closes after SIGNED_IN_CLOSE_MS without sending closed', async () => {
  vi.useFakeTimers()
  const { calls, unbind } = connectWire()
  unbindConn = unbind

  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'anthropic', url: AUTH_URL, phase: 'open' })
  const { host, root } = await mount(h(OauthTileHost))
  expect(host.querySelector('[data-oauth-signed-in]')).toBeNull()

  await act(async () => {
    handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'anthropic', url: AUTH_URL, phase: 'signed_in' })
  })

  expect(host.querySelector('[data-oauth-signed-in]')?.textContent).toContain('Signed in')
  expect(useOauthTiles.getState().flows[FLOW]?.phase).toBe('signed_in')

  await act(async () => {
    vi.advanceTimersByTime(SIGNED_IN_CLOSE_MS)
  })

  expect(host.querySelector('[data-oauth-tile]')).toBeNull()
  expect(useOauthTiles.getState().flows[FLOW]).toBeUndefined()
  expect(useWebViews.getState().views[FLOW]).toBeUndefined()
  expect(calls).toEqual([])

  act(() => root.unmount())
})

test('iOS phone renders the full-screen OAuth tile with safe-chrome wrapper, "Sign in to <host>", Cancel, and Close', async () => {
  mockMatchMedia(true)
  const { calls, unbind } = connectWire()
  unbindConn = unbind

  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'anthropic', url: AUTH_URL, phase: 'open' })
  const { host, root } = await mount(h(OauthTileHost))

  const phoneTile = host.querySelector<HTMLElement>('[data-phone-oauth-tile]')!
  expect(phoneTile).not.toBeNull()
  expect(phoneTile.className).toContain('pt-[var(--safe-top)]')
  expect(phoneTile.className).toContain('pb-[var(--safe-bottom)]')
  expect(phoneTile.querySelector('[data-oauth-title]')?.textContent).toBe('Sign in to accounts.example.com')

  const cancelBtn = [...phoneTile.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Cancel')!
  expect(cancelBtn).toBeDefined()
  expect(phoneTile.querySelector('button[aria-label="Close"]')).not.toBeNull()

  await act(async () => cancelBtn.click())
  expect(calls).toEqual([{ method: 'oauth_cancel', params: [FLOW] }])
  expect(host.querySelector('[data-phone-oauth-tile]')).toBeNull()

  act(() => root.unmount())
})
