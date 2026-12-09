// "Stop and hold queue": a chevron beside Stop while steers are queued; its item sends the same `cancel` with
// `hold_queue: true`, a plain Stop sends exactly what it always did. Real Composer over `makeApi` and a recording socket.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { notify } from '@/lib/notify'
import type * as Rpc from '@/lib/rpc'
import { type Api, makeApi } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { modelRequirements } from './requirements'
import { FRESH } from './slash'

const h0 = vi.hoisted(() => ({ api: null as unknown }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn(), useRouterState: () => '/' }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => false, release: async () => undefined }))

window.HTMLElement.prototype.scrollIntoView = () => {}

const S = 's1'
const conn = scope('local').connection
const wire = vi.fn<(method: string, params: unknown[]) => Promise<unknown>>()
let root: Root
let host: HTMLDivElement

const stopButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="Stop"]')
const chevron = () => host.querySelector<HTMLButtonElement>('button[aria-label="More stop options"]')
const item = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((i) => i.textContent === 'Stop and hold queue')
const cancels = () => wire.mock.calls.filter(([m]) => m === 'cancel')
const key = (el: Element | null | undefined, k: string) =>
  act(async () => void el?.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })))
/** The tap the Stop button reads: down then up with no hold (`lib/hold`). */
const tapStop = async () => {
  const b = stopButton()!
  b.setPointerCapture = () => {}
  await act(async () => void b.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 1, clientY: 1 })))
  await act(async () => void b.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, button: 0, clientX: 1, clientY: 1 })))
}

async function mount(queued: { id: string; text: string; held?: boolean }[], running = true) {
  await act(async () => useSessions.getState().loadHistory(S, { ...FRESH, running, queued }, 'replace'))
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(Composer, { session: S, pane: null }) as ReactNode))))
}

beforeEach(() => {
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY, [S]: EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  vi.mocked(notify.error).mockClear()
  wire.mockReset().mockImplementation(async (method) => (method.startsWith('list_') ? [] : null))
  h0.api = makeApi({ call: <T>(method: string, params: unknown[]) => wire(method, params) as Promise<T> }) as Api
  const methods = [...modelRequirements.methods, 'list_sessions', 'list_skills', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  conn.setState({
    state: 'open',
    client: { probe: vi.fn() } as unknown as RpcClient,
    discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() },
    info: { default_model: 'm', default_effort: null, favorite_models: [] } as unknown as Info,
  })
})
afterEach(() => {
  act(() => root.unmount())
  host.remove()
  document.body.innerHTML = ''
})

test('an empty queue: today\'s Stop alone, no chevron; a tap sends cancel(session, root, stop) with no 4th param', async () => {
  await mount([])
  expect(stopButton()).not.toBeNull()
  expect(chevron()).toBeNull()
  await tapStop()
  expect(cancels()).toEqual([['cancel', [S, 'root', 'stop']]])
})

test('only held inputs queued: nothing left to hold, so no chevron', async () => {
  await mount([{ id: 'a', text: 'one', held: true }])
  expect(chevron()).toBeNull()
})

test('with a queued message the chevron offers "Stop and hold queue"; plain Stop is unchanged', async () => {
  await mount([{ id: 'a', text: 'one' }])
  expect(chevron()?.getAttribute('aria-haspopup')).toBe('menu')
  expect(chevron()?.getAttribute('aria-expanded')).toBe('false')
  await key(chevron(), 'Enter')
  expect(item()).toBeDefined()
  await key(document.activeElement ?? document.body, 'Escape')
  expect(item()).toBeUndefined()
  await tapStop()
  expect(cancels()).toEqual([['cancel', [S, 'root', 'stop']]])
})

test('choosing it sends cancel with hold_queue true as the 4th param, once', async () => {
  await mount([{ id: 'a', text: 'one' }, { id: 'b', text: 'two' }])
  await key(chevron(), 'Enter')
  await key(item(), 'Enter')
  expect(cancels()).toEqual([['cancel', [S, 'root', 'stop', true]]])
  expect(item()).toBeUndefined()
})

test('keyboard: Space opens the menu, the item takes focus, Escape closes and returns focus to the chevron', async () => {
  await mount([{ id: 'a', text: 'one' }])
  await key(chevron(), ' ')
  const it = item()
  expect(it).toBeDefined()
  expect(document.activeElement).toBe(it)
  expect(it?.closest('[role="menu"]')).not.toBeNull()
  await key(it, 'Escape')
  await act(async () => void (await new Promise((r) => setTimeout(r, 30))))
  expect(item()).toBeUndefined()
  expect(document.activeElement).toBe(chevron())
  expect(cancels()).toEqual([])
})

test('a failed hold-stop toasts the error', async () => {
  await mount([{ id: 'a', text: 'one' }])
  wire.mockImplementation(async (method) => {
    if (method === 'cancel') throw new Error('no such turn')
    return method.startsWith('list_') ? [] : null
  })
  await key(chevron(), 'Enter')
  await key(item(), 'Enter')
  expect(notify.error).toHaveBeenCalledWith('no such turn')
})
