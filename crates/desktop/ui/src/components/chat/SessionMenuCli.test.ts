import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL, useEngines } from '@/link/engines'
import type * as Rpc from '@/lib/rpc'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { tileId } from '@/lib/tiles'
import { useSessions } from '@/store/sessions'
import { terminalPath, useUserTerminals } from '@/store/terminals'
import { resetTrace, setTrace } from '@/lib/trace'
import { SessionMenu } from './SessionMenu'

const { rows, engineShell, shellInput } = vi.hoisted(() => ({
  rows: { value: [{ id: 's1', here: true, owner: 'me', tags: [] }, { id: 's2', here: true, owner: 'me', tags: [] }] as object[] },
  engineShell: vi.fn(async (_engine?: string | null, shell?: string | null) => ({ engine: 'me', shell: shell ?? 'main' })),
  shellInput: vi.fn(async () => null),
}))

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('@/lib/popout', () => ({ POPOUT: false, canPopout: () => false, isPopout: () => false, openPopout: vi.fn(), routeWindow: (href: string) => ({ kind: 'page', path: href }) }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) => select({ location: { pathname: '/c/s1' } }),
}))
const answers: Record<string, () => unknown> = {
  list_sessions: () => rows.value,
  mesh_status: () => ({ self_id: 'me', self_name: 'me', peers: [] }),
  get_approvals: () => ({ global: true, session: true }),
  get_communication: () => ({ global: true, effective: true, scope: 'owner', alias: null }),
  get_always_ask: () => ({ global: [], session: [], inherited: [] }),
}
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () =>
    new Proxy({}, {
      get: (_, k: string) => (k === 'engine_shell' ? engineShell : k === 'shell_input' ? shellInput : async () => (answers[k] ?? (() => []))()),
    }),
}))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  const store = m.createConnection()
  // A client whose shell has already printed, so the command is sent without waiting out the cap.
  store.setState({ client: { stream: async (_m: string, _p: unknown[], _u: string, on: (c: unknown) => void) => (queueMicrotask(() => on({ type: 'data', data: 'JCA=' })), async () => {}) } as never })
  return { ...m, useConnection: readyConnection(store) }
})

const mac = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15'
const iphone = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15'

beforeEach(() => {
  rows.value = [{ id: 's1', here: true, owner: 'me', tags: [] }, { id: 's2', here: true, owner: 'me', tags: [] }]
  Object.assign(window, { __TAURI_INTERNALS__: {} })
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(mac)
  useEngines.setState({ active: LOCAL })
  useUserTerminals.getState().clear()
  engineShell.mockClear()
  shellInput.mockClear()
})
afterEach(() => {
  vi.restoreAllMocks()
  Reflect.deleteProperty(window, '__TAURI_INTERNALS__')
  untile()
  document.body.innerHTML = ''
})

/** Mounts chat s1's ⋯ menu, opens it, and returns its item labels with a click on any of them. */
async function menu(session = 's1') {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient({ defaultOptions: { queries: { retry: false } } }) }, h(SessionMenu, { session }))))
  await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="Session menu"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))
  const labels = await vi.waitFor(() => {
    const all = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((m) => m.textContent ?? '')
    expect(all).toContain('Tools…')
    return all
  })
  const click = async (label: string) => {
    const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === label)!
    await act(async () => {
      item.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }))
    })
  }
  return { labels, click, close: () => act(async () => root.unmount()) }
}

test('a local chat on the desktop offers Open in CLI and New CLI session', async () => {
  const m = await menu()
  expect(m.labels).toContain('Open in CLI')
  expect(m.labels).toContain('New CLI session')
  await m.close()
})

test('a phone gets neither item (narrow layout, or the iOS shell)', async () => {
  const narrow = window.matchMedia
  window.matchMedia = ((q: string) => ({ ...narrow(q), matches: true })) as never
  let m = await menu()
  expect(m.labels).not.toContain('Open in CLI')
  expect(m.labels).not.toContain('New CLI session')
  await m.close()
  window.matchMedia = narrow
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(iphone)
  m = await menu()
  expect(m.labels).not.toContain('Open in CLI')
  expect(m.labels).not.toContain('New CLI session')
  await m.close()
})

test('a remote engine selected, or a chat another machine owns, gets no Open in CLI (a remote engine no New CLI session either)', async () => {
  useEngines.setState({ active: 'peer-9' })
  let m = await menu()
  expect(m.labels).not.toContain('Open in CLI')
  expect(m.labels).not.toContain('New CLI session')
  await m.close()
  useEngines.setState({ active: LOCAL })
  rows.value = [{ id: 's1', here: false, owner: 'peer-9', tags: [] }]
  m = await menu()
  expect(m.labels).not.toContain('Open in CLI')
  expect(m.labels).toContain('New CLI session')
  await m.close()
})

test('clicking Open in CLI opens a terminal tile beside the chat and types `t --resume s1`', async () => {
  tiling(['s1'])
  const m = await menu()
  await m.click('Open in CLI')
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(1))
  expect(engineShell).toHaveBeenCalledTimes(1)
  const [shell, text, , engine] = shellInput.mock.calls[0] as unknown as [string, string, null, string]
  expect(text).toBe('t --resume s1\r')
  const term = useUserTerminals.getState().terminals[0]!
  expect(term).toMatchObject({ shell, engine })
  const leaf = tileLeaf(tileId('view', '', terminalPath(term)))
  expect(usePanes.getState().leaves).toEqual(['s1', leaf])
  expect(usePanes.getState().selected).toBe(leaf)
  await m.close()
})

test('clicking New CLI session types plain `t`', async () => {
  tiling(['s1'])
  const m = await menu()
  await m.click('New CLI session')
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(1))
  expect((shellInput.mock.calls[0] as unknown as [string, string])[1]).toBe('t\r')
  await m.close()
})

test('Open in CLI for chat s2 still opens its tile and types `t --resume s2` after s1 opened in the CLI and a New CLI session tab', async () => {
  tiling(['s1'])
  let m = await menu('s1')
  await m.click('Open in CLI')
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(1))
  m = await menu('s1')
  await m.click('New CLI session')
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(2))
  expect(engineShell).toHaveBeenCalledTimes(2)

  usePanes.getState().show('s2')
  m = await menu('s2')
  await m.click('Open in CLI')
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(3))
  expect(engineShell).toHaveBeenCalledTimes(3)
  const [shell, text] = shellInput.mock.calls[2] as unknown as [string, string]
  expect(text).toBe('t --resume s2\r')
  const term = useUserTerminals.getState().terminals.find((t) => t.shell === shell)!
  expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', terminalPath(term))))
})

/** One mouse press as a browser dispatches it, each event in its own act (a re-render may run between them). */
const press = async (el: Element) => {
  for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) {
    const init = { bubbles: true, cancelable: true, button: 0, pointerType: 'mouse', pointerId: 1, isPrimary: true } as MouseEventInit
    await act(async () => void el.dispatchEvent(new MouseEvent(type, init)))
  }
}

// Regression pin: pins today's behaviour only. qa's release bug did not reproduce in jsdom or real WebKit (01a24c36), so this is not proof of a fix.
test("regression pin (pins current behaviour; qa's release bug is not reproduced in jsdom or WebKit, see 01a24c36): a real mouse press opens the menu, one full press on Open in CLI runs it", async () => {
  tiling(['s1'])
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient({ defaultOptions: { queries: { retry: false } } }) }, h(SessionMenu, { session: 's1' }))))
  await press(host.querySelector('[aria-label="Session menu"]')!)
  await vi.waitFor(() => expect(document.querySelector('[role="menuitem"]')).not.toBeNull())
  await act(async () => void (await new Promise((r) => setTimeout(r, 50))))
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === 'Open in CLI')!
  await press(item)
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(1))
  await act(async () => root.unmount())
})

/** The subagent `c1` of chat `s1`, as the app has it: a list row with a parent and the loaded session's `parent` field. */
const child = () => {
  rows.value = [{ id: 's1', here: true, owner: 'me', tags: [] }, { id: 'c1', here: true, owner: 'me', tags: [], parent: 's1' }]
  useSessions.setState((s) => ({ sessions: { ...s.sessions, c1: { ...s.sessions.c1, parent: 's1' } as never } }))
}

// Regression pin: pins today's behaviour only. qa's release bug did not reproduce in jsdom or real WebKit (01a24c36), so this is not proof of a fix.
test("regression pin (pins current behaviour; qa's release bug is not reproduced in jsdom or WebKit, see 01a24c36): a subagent’s chat, one full press on Open in CLI types `t --resume c1`", async () => {
  child()
  tiling(['c1'])
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient({ defaultOptions: { queries: { retry: false } } }) }, h(SessionMenu, { session: 'c1' }))))
  await press(host.querySelector('[aria-label="Session menu"]')!)
  await vi.waitFor(() => expect([...document.querySelectorAll('[role="menuitem"]')].map((m) => m.textContent)).toContain('Open parent'))
  await act(async () => void (await new Promise((r) => setTimeout(r, 50))))
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === 'Open in CLI')!
  expect(item.hasAttribute('data-disabled')).toBe(false)
  await press(item)
  await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(1))
  expect((shellInput.mock.calls[0] as unknown as [string, string])[1]).toBe('t --resume c1\r')
  const term = useUserTerminals.getState().terminals[0]!
  expect(usePanes.getState().leaves).toEqual(['c1', tileLeaf(tileId('view', '', terminalPath(term)))])
  await act(async () => root.unmount())
})

test('with the interaction trace on, opening the menu, choosing Open in CLI and the menu closing are recorded in that order', async () => {
  setTrace(true, false)
  try {
    tiling(['s1'])
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient({ defaultOptions: { queries: { retry: false } } }) }, h(SessionMenu, { session: 's1' }))))
    await press(host.querySelector('[aria-label="Session menu"]')!)
    await vi.waitFor(() => expect(document.querySelector('[role="menuitem"]')).not.toBeNull())
    await act(async () => void (await new Promise((r) => setTimeout(r, 50))))
    await press([...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === 'Open in CLI')!)
    await vi.waitFor(() => expect(shellInput).toHaveBeenCalledTimes(1))
    const log = (window as unknown as { __theuthTrace: Array<Record<string, unknown>> }).__theuthTrace
    const at = (pred: (r: Record<string, unknown>) => boolean, from = 0) => log.findIndex((r, i) => i >= from && pred(r))
    const opened = at((r) => r.k === 'menu.openchange' && r.open === true)
    const selected = at((r) => r.k === 'menu.select')
    const closed = at((r) => r.k === 'menu.openchange' && r.open === false, selected)
    expect(opened).toBeGreaterThanOrEqual(0)
    expect(selected).toBeGreaterThan(opened)
    expect(closed).toBeGreaterThan(selected)
    expect(log[opened]).toMatchObject({ menu: 'session', open: true, cause: 'ptr.down:session-menu' })
    expect(log[selected]).toMatchObject({ item: 'open-in-cli', session: 's1' })
    expect(log[closed]).toMatchObject({ menu: 'session', open: false })
    expect(String(log[closed]!.cause)).toMatch(/^ptr\./)
    await act(async () => root.unmount())
  } finally {
    resetTrace()
  }
})
