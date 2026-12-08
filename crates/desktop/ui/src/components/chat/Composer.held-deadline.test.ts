// One owner of a send's wait (lib/outbox `deadline`): while a write is held for the connection nothing was sent, so the
// 15 s "Not sent" clock must not run; it runs from the moment the call goes out on an open socket. Drives the real
// Composer over the real client wrapper (`makeApi(queueing(..))`) with a fake engine socket.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { notify } from '@/lib/notify'
import { queueing, useOutbox } from '@/lib/outbox'
import type * as Rpc from '@/lib/rpc'
import { type Api, makeApi } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { modelRequirements } from './requirements'
import { FRESH } from './slash'

const h0 = vi.hoisted(() => ({ api: null as unknown, navigate: vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => h0.navigate, useRouterState: () => '/' }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => false, release: async () => undefined }))

window.HTMLElement.prototype.scrollIntoView = () => {}

const SESSION = 's1'
const HUD = 'desk'
const conn = scope('local').connection
const probe = vi.fn()
/** What reached the engine socket, by method; `reply` decides each call's answer. */
const wire = vi.fn<(method: string, params: unknown[]) => Promise<unknown>>()
let root: Root | null = null
let host: HTMLDivElement

const sendButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="Send"]')
const click = async (el: Element | null | undefined) => {
  await act(async () => void (el as HTMLElement | undefined)?.click())
}
const connection = (state: 'open' | 'reconnecting') => act(async () => conn.getState().setConnState(state))
const sent = () => wire.mock.calls.filter(([m]) => m === 'send_input')
const wait = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))
const say = async (key: string, text: string) => {
  await act(async () => useDrafts.getState().setText(key, text))
  await click(sendButton())
}
const button = (text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent === text)

async function mount(props: { session: string | null; resolveSession?: () => Promise<string> }) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  await act(async () =>
    root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(Composer, { ...props, pane: null }) as ReactNode))),
  )
}

beforeEach(() => {
  vi.useFakeTimers()
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY, [SESSION]: EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  for (const id of [SESSION, HUD]) useSessions.getState().loadHistory(id, { ...FRESH }, 'replace')
  useOutbox.setState({ held: [] })
  vi.mocked(notify.error).mockClear()
  probe.mockClear()
  wire.mockReset().mockImplementation(async (method) => (method === 'send_input' ? SESSION : method.startsWith('list_') ? [] : null))
  h0.api = makeApi(queueing(conn, { call: <T>(method: string, params: unknown[]) => wire(method, params) as Promise<T> })) as Api
  const methods = [...modelRequirements.methods, 'list_sessions', 'list_skills', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  conn.setState({
    state: 'reconnecting',
    client: { probe } as unknown as RpcClient,
    discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() },
    info: { default_model: 'm', default_effort: null, favorite_models: [] } as unknown as Info,
  })
})

afterEach(() => {
  act(() => root?.unmount())
  root = null
  host.remove()
  document.body.innerHTML = ''
  vi.useRealTimers()
})

test('resolveSession: a send held longer than 15 s is not "Not sent" while held, and goes once when the connection returns', async () => {
  await mount({ session: null, resolveSession: async () => HUD })
  await say('', 'hello desk')
  expect(sent()).toEqual([])
  await wait(20_000)
  // Still waiting for the connection, so nothing failed and nothing was discarded.
  expect(notify.error).not.toHaveBeenCalled()
  expect(useOutbox.getState().held).toHaveLength(1)
  await connection('open')
  await wait(0)
  expect(sent().map((c) => (c[1] as unknown[]).slice(0, 2))).toEqual([[HUD, 'hello desk']])
  expect(notify.error).not.toHaveBeenCalled()
  expect(useDrafts.getState().by['']?.text ?? '').toBe('')
})

test('resolveSession: sending again while the first is held cannot queue a second copy: one send_input after reconnect', async () => {
  await mount({ session: null, resolveSession: async () => HUD })
  await say('', 'hello desk')
  await wait(20_000)
  // The old 15 s timeout freed the box here, and a retyped message queued behind the stale one.
  await say('', 'hello desk, again')
  await connection('open')
  await wait(0)
  expect(sent()).toHaveLength(1)
  expect((sent()[0]![1] as unknown[])[1]).toBe('hello desk')
})

test('Discard on a held send, then the connection returns: nothing is sent', async () => {
  await mount({ session: SESSION })
  await say(SESSION, 'never mind')
  await wait(20_000)
  expect(host.textContent).not.toContain('Not sent')
  await click(button('Discard'))
  await connection('open')
  await wait(0)
  expect(sent()).toEqual([])
  expect(useOutbox.getState().held).toEqual([])
  expect(notify.error).not.toHaveBeenCalled()
})

test('a steer that finds the socket dropped mid-send (after the interrupt) is held, not "Not sent" after 15 s, and goes once when it returns', async () => {
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: true }, 'replace')
  await connection('open')
  // The interrupt is answered, then the socket drops before the steer itself goes out.
  wire.mockImplementation(async (method) => {
    if (method === 'cancel') conn.getState().setConnState('reconnecting')
    return method === 'steer' ? SESSION : method.startsWith('list_') ? [] : null
  })
  await mount({ session: SESSION })
  await act(async () => useDrafts.getState().setText(SESSION, 'steer me'))
  const box = host.querySelector('textarea')!
  await act(async () => void box.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', metaKey: true, bubbles: true })))
  const steers = () => wire.mock.calls.filter(([m]) => m === 'steer')
  expect(wire.mock.calls.some(([m]) => m === 'cancel')).toBe(true)
  expect(steers()).toEqual([])
  await wait(20_000)
  expect(host.textContent).not.toContain('Not sent')
  expect(notify.error).not.toHaveBeenCalled()
  await connection('open')
  await wait(0)
  expect(steers()).toHaveLength(1)
  expect(steers()[0]![1]).toEqual(expect.arrayContaining([SESSION, 'steer me']))
})

test('a send dispatched on an open socket that gets no reply still times out after 15 s: "Not sent" with Retry, and the socket is probed', async () => {
  await connection('open')
  wire.mockImplementation(() => new Promise(() => {}))
  await mount({ session: SESSION })
  await say(SESSION, 'is anyone there')
  expect(sent()).toHaveLength(1)
  await wait(14_000)
  expect(host.textContent).not.toContain('Not sent')
  expect(probe).not.toHaveBeenCalled()
  await wait(1_100)
  expect(host.textContent).toContain('Not sent')
  expect(button('Retry')).toBeDefined()
  expect(probe).toHaveBeenCalledWith('send-timeout')
  expect(useDrafts.getState().by[SESSION]).toMatchObject({ text: 'is anyone there', unsent: expect.any(String) })
})
