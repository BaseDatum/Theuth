import '../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createContext, createElement as h, useContext, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { IDBFactory } from 'fake-indexeddb'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { PauseAllBanner } from '@/components/chat/PauseAllBanner'
import { Loop } from '@/components/settings/Loop'
import type * as Rpc from '@/lib/rpc'
import { makeApi, type Api } from '@/rpc/bindings/client'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import { RpcClient, RpcError } from '@/rpc/client'
import { sharedDiscoveryCache } from '@/rpc/discovery-cache'
import type { ConnState, DropReason, Transport } from '@/rpc/transport'
import { readTopic } from '@/rpc/topics'
import { scope } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import { useNotices } from '@/store/notices'
import { dispatch } from '@/store/sessions'
import { RETRY_DELAYS_MS, type PauseAll } from '@/store/pause-all'
import { AskDialog } from '@/components/notebooks/AskDialog'
import { RoutineChat } from '@/components/routines/RoutineChat'
import { Thread } from '@/components/tasks/TaskDetail'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { PhoneStatusLine } from './PhoneStatusLine'
import { StatusBar } from './StatusBar'

notifyManager.setScheduler(queueMicrotask)

// The master kill switch end to end, against a mocked engine: `pause_all_get() -> PauseAll`, `pause_all_set(paused)`
// (idempotent) and the `PauseAllChanged` event on the agent events topic. Nothing here can reach a real engine.
const layout = vi.hoisted(() => ({ mobile: false }))
/** A subtree can pin the layout (the phone line beside the desktop bar); outside one, `layout.mobile` rules. */
const MobileCtx = createContext<boolean | null>(null)
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => useContext(MobileCtx) ?? layout.mobile }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => new Proxy({} as Record<string, unknown>, { get: () => async () => null }),
}))

const IDLE: PauseAll = { paused: false, since_ms: null, set_by: null }
const SINCE = new Date(2026, 11, 6, 14, 59).getTime()
const PAUSED: PauseAll = { paused: true, since_ms: SINCE, set_by: '333' }

const engine = vi.hoisted(() => ({
  state: { paused: false, since_ms: null, set_by: null } as PauseAll,
  /** What `pause_all_set` does: by default the engine flips and answers; a test makes it refuse. */
  set: undefined as unknown as (paused: boolean) => Promise<PauseAll>,
}))
const get = vi.fn(async () => engine.state)
const set = vi.fn(async (paused: boolean) => engine.set(paused))
const api = { pause_all_get: get, pause_all_set: set } as unknown as Api
const flip = async (paused: boolean): Promise<PauseAll> => (engine.state = paused ? PAUSED : IDLE)
engine.set = flip

const METHODS = ['pause_all_get', 'pause_all_set']
function discovery(methods: string[]): Discovery {
  const document = {
    openrpc: '1.3.2',
    info: { title: 'theuth', version: '2.33.5' },
    methods: methods.map((name) => ({ name, params: [], result: { schema: {}, 'x-theuth-receiverSchema': {} } })),
    components: { schemas: {} },
    'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
  } as unknown as DiscoveryDocument
  return {
    phase: 'ready',
    capabilities: { serverVersion: '2.33.5', protocolVersion: { major: 1, minor: 0 }, schemaHash: '0'.repeat(64), plugins: [] },
    document,
    unavailable: new Set(),
  }
}

const st = scope('local')
const roots: { root: Root; host: HTMLElement }[] = []

beforeEach(() => {
  generation = 1
  engine.state = IDLE
  engine.set = flip
  get.mockClear()
  get.mockImplementation(async () => engine.state)
  set.mockClear()
  useNotices.getState().clear()
  useEventRate.getState().reset()
  st.pauseAll.setState({ paused: false, sinceMs: null, setBy: null, pending: false, error: null, missing: false, unknown: false, retrying: false })
  st.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: null, api, client: { generation: 1, retryNow: vi.fn() } as unknown as RpcClient, discovery: discovery(METHODS) })
  st.approvals.setState({ pending: [] })
  st.asks.setState({ pending: [] })
  st.secretRequests.setState({ pending: [] })
  layout.mobile = false
})
afterEach(() => {
  vi.useRealTimers()
  for (const { root, host } of roots.splice(0)) {
    act(() => root.unmount())
    host.remove()
  }
  document.body.innerHTML = ''
})

async function mount(...els: ReactElement[]) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  roots.push({ root, host })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, ...els)))
  return host
}
/** The bar, Settings › Agent loop and a chat banner, all live at once. */
const everything = () => mount(h(StatusBar), h(Loop), h(PauseAllBanner))

/** Controls by role and accessible name (aria-label, else text): each name below must match exactly one control. */
const named = (role: 'button' | 'switch', name: string) =>
  [...document.querySelectorAll<HTMLElement>(role === 'switch' ? '[role="switch"]' : 'button:not([role])')].filter(
    (el) => (el.getAttribute('aria-label') ?? el.textContent?.replace(/\s+/g, ' ').trim()) === name,
  )
const one = (role: 'button' | 'switch', name: string) => {
  const found = named(role, name)
  expect(found, `${role} "${name}"`).toHaveLength(1)
  return found[0]!
}
const barPause = () => named('button', 'Pause agents')[0] ?? null
const chip = () => named('button', 'Automation paused · Resume automation')[0] ?? null
const unknownButton = () => named('button', 'Pause state unknown, open options')[0] ?? null
const popover = () => document.querySelector<HTMLElement>('[data-pause-all-popover]')
const guard = () => one('button', 'Pause everything')
const toggle = () => named('switch', 'Pause everything')[0] ?? null
const banner = () => document.querySelector<HTMLElement>('[data-pause-all-banner]')
const bannerResume = () => [...banner()!.querySelectorAll('button')].find((b) => b.textContent === 'Resume')
const popoverButton = (name: string) => [...(popover()?.querySelectorAll('button') ?? [])].find((b) => text(b) === name)
/** The unknown control's popover, opened as a user does (a no-op while it is open). */
const openUnknown = async () => {
  if (!popover()) await click(unknownButton())
}
/** The popover's Retry. */
const retryFromPopover = async () => {
  await openUnknown()
  await click(popoverButton('Retry'))
}
const statuses = () => [...document.querySelectorAll('[role="status"]')].map((el) => text(el)).filter(Boolean)
const alerts = () => [...document.querySelectorAll('[role="alert"]')].map((a) => a.textContent)
const click = (el: Element | null | undefined) => act(async () => void (el as HTMLElement).click())
const text = (el: Element | null) => el?.textContent?.replace(/\s+/g, ' ').trim()
/** The engine's event, as it arrives: through the real topic table (`readTopic`), then the real dispatcher. */
const event = (p: PauseAll) => {
  const e = readTopic({ topic: 'agent.events', version: 1, event: { type: 'PauseAllChanged', paused: p.paused, since_ms: p.since_ms, set_by: p.set_by } }, () => {
    throw new Error('malformed')
  })
  expect(e, 'agent.events@1 routes PauseAllChanged (a missing TOPICS entry drops it)').toBeDefined()
  return act(async () => dispatch([e!]))
}
/** A `pause_all_get` the engine refuses to answer. */
const failGet = () => get.mockImplementation(async () => {
  throw new Error('engine busy')
})
/** The App's reconnect, as `RpcClient` reports it: the socket drops (new generation, discovery `connecting`), comes back (another generation, `discovering`), then discovery is ready again. */
let generation = 1
const reconnect = async () => {
  const doc = st.connection.getState().discovery
  const down = (n: number, phase: 'connecting' | 'discovering') =>
    act(async () => {
      generation = n
      st.connection.setState({ client: { generation, retryNow: vi.fn() } as unknown as RpcClient, discovery: { ...doc, phase } as Discovery })
    })
  await act(async () => st.connection.setState({ state: 'reconnecting' }))
  await down(generation + 1, 'connecting')
  await act(async () => st.connection.setState({ state: 'open' }))
  await down(generation + 1, 'discovering')
  await act(async () => st.connection.setState({ discovery: discovery(METHODS) }))
}
const SETTLE = async (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))

test('the bar control opens the guard popover and only its button pauses; Escape closes it; the Settings switch pauses and resumes', async () => {
  await everything()
  expect(barPause()!.textContent).toContain('Pause')
  expect(chip()).toBeNull()
  expect(banner()).toBeNull()
  await click(barPause())
  expect(set).not.toHaveBeenCalled()
  expect(text(popover())).toContain('Pause agent automation on all your machines?')
  await act(async () => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
  expect(popover()).toBeNull()
  expect(set).not.toHaveBeenCalled()
  await click(barPause())
  await click(guard())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(text(chip())).toBe('Automation paused · Resume')

  set.mockClear()
  await click(chip())
  expect(set).toHaveBeenCalledExactlyOnceWith(false)
  expect(chip()).toBeNull()

  set.mockClear()
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  await click(toggle())
  expect(set).toHaveBeenLastCalledWith(true)
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  await click(toggle())
  expect(set.mock.calls).toEqual([[true], [false]])
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
})

test('Settings › Agent loop opens with the Pause everything row and its one-line description', async () => {
  await mount(h(Loop))
  const row = toggle()!.closest('[data-settings-row]')!
  expect(text(row)).toContain('Stops agent automation on all your machines until you resume: desks, task pickups, reminders, schedules and their jobs. Sessions you drive keep running, subagents included, and so do your terminals.')
  expect(text(row)).not.toContain('messages you send')
  expect(text(row)).not.toContain('Stops every running agent')
  expect(document.querySelector('[data-settings-row]')).toBe(row)
})

test('a PauseAllChanged event flips the bar, the Settings switch and the chat banner without a click, and back', async () => {
  await everything()
  await event(PAUSED)
  expect(set).not.toHaveBeenCalled()
  expect(barPause()).toBeNull()
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(text(banner())).toContain('Automation paused')
  expect(text(banner())).toContain('Your chats run. Wakes, reminders, routines wait.')
  await event(IDLE)
  expect(barPause()).not.toBeNull()
  expect(chip()).toBeNull()
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  expect(banner()).toBeNull()
})

test('paused: the desktop bar says Automation paused · Resume, tinted, and its title says when and where', async () => {
  engine.state = PAUSED
  const host = await mount(h(StatusBar))
  expect(text(chip())).toBe('Automation paused · Resume')
  // The live region is a sibling of the button, never its wrapper, and says when and from where.
  expect(chip()!.closest('[role="status"]')).toBeNull()
  expect(chip()!.title).toContain('paused 14:59 from 333')
  expect(statuses()).toEqual(['paused 14:59 from 333'])
  const bar = host.querySelector<HTMLElement>('[data-status-bar]')!
  expect(bar.dataset.paused).toBe('true')
  expect(bar.style.backgroundImage).toContain('--share-amber')
})

test('paused: the phone line shows the chip in place of the rate; Resume there resumes', async () => {
  layout.mobile = true
  engine.state = PAUSED
  const host = await mount(h(PhoneStatusLine))
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(host.textContent).not.toContain('ev/s')
  await click(chip())
  expect(set).toHaveBeenCalledExactlyOnceWith(false)
  expect(chip()).toBeNull()
  expect(host.textContent).toContain('ev/s')
  expect(one('button', 'Pause agents')).toBe(barPause())
})

test('the phone line has the same guarded Pause button', async () => {
  layout.mobile = true
  await mount(h(PhoneStatusLine))
  await click(barPause())
  expect(set).not.toHaveBeenCalled()
  expect(guard()!.className).toContain('pointer-coarse:min-h-11')
  await click(guard())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(text(chip())).toBe('Automation paused · Resume')
})

test('the chat shows the banner while paused, and its Resume resumes', async () => {
  engine.state = PAUSED
  await mount(h(PauseAllBanner))
  expect(text(banner())).toContain('Automation paused')
  expect(banner()!.querySelector('button')!.closest('[role="status"]')).toBeNull()
  expect(statuses()).toEqual(['Automation paused'])
  await click(bannerResume())
  expect(set).toHaveBeenCalledExactlyOnceWith(false)
  expect(banner()).toBeNull()
})

test('a reconnect reads pause_all_get again: a flip made while disconnected shows after it', async () => {
  await everything()
  expect(get).toHaveBeenCalledTimes(1)
  expect(barPause()).not.toBeNull()
  engine.state = PAUSED
  await reconnect()
  expect(get).toHaveBeenCalledTimes(2)
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(banner()).not.toBeNull()
})

test('a reply that lands after a newer PauseAllChanged does not overwrite it, and pending clears', async () => {
  const reply = Promise.withResolvers<void>()
  engine.set = async (paused) => {
    await reply.promise
    return flip(paused)
  }
  await everything()
  await click(barPause())
  await click(guard())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(st.pauseAll.getState().pending).toBe(true)
  // The engine paused for us, then another machine resumed: the event is the newer word, and our reply the older one.
  await event(IDLE)
  reply.resolve()
  await act(async () => void (await reply.promise))
  expect(st.pauseAll.getState().pending).toBe(false)
  expect(st.pauseAll.getState().paused).toBe(false)
  expect(chip()).toBeNull()
  expect(banner()).toBeNull()
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  expect(toggle()!.hasAttribute('disabled')).toBe(false)
  expect(alerts()).toEqual([])
})

test('a failed pause_all_get shows the unknown state on the bar and in Settings, hides the banner, and swaps the Pause button for the unknown control (the switch stays enabled, drawn off)', async () => {
  st.pauseAll.setState({ paused: true, sinceMs: SINCE, setBy: '333' }) // a stale "paused" from before the drop
  failGet()
  await everything()
  expect(text(unknownButton())).toBe('Pause state unknown')
  expect(statuses()).toEqual(['Pause state unknown'])
  expect(barPause()).toBeNull()
  expect(chip()).toBeNull()
  expect(banner()).toBeNull()
  expect(document.querySelector<HTMLElement>('[data-status-bar]')!.dataset.paused).not.toBe('true')
  expect(toggle()!.hasAttribute('disabled')).toBe(false)
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  expect(document.querySelector('[aria-checked="mixed"]')).toBeNull()
  const row = toggle()!.closest('[data-settings-row]')!
  expect(text(row)).toContain('State unknown.')
  expect(text(row)).toContain('Retry')
  expect(alerts()).toEqual([])
})

test('a failed pause_all_get shows the unknown state on the phone line too', async () => {
  layout.mobile = true
  failGet()
  const host = await mount(h(PhoneStatusLine), h(PauseAllBanner))
  expect(text(unknownButton())).toBe('Pause state unknown')
  expect(barPause()).toBeNull()
  expect(banner()).toBeNull()
  expect(host.textContent).toContain('ev/s')
})

test('a successful read, Retry, or a PauseAllChanged clears the unknown state; a failed Retry keeps it', async () => {
  failGet()
  await everything()
  expect(unknownButton()).not.toBeNull()
  // Retry reads again; the engine still fails: still unknown.
  await retryFromPopover()
  expect(get).toHaveBeenCalledTimes(2)
  expect(unknownButton()).not.toBeNull()
  expect(barPause()).toBeNull()
  // Retry, the engine answers paused.
  engine.state = PAUSED
  get.mockImplementation(async () => engine.state)
  await retryFromPopover()
  expect(get).toHaveBeenCalledTimes(3)
  expect(unknownButton()).toBeNull()
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(banner()).not.toBeNull()
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(toggle()!.hasAttribute('disabled')).toBe(false)

  // Unknown again (a reconnect whose read fails), then an event settles it without any read.
  failGet()
  await reconnect()
  expect(unknownButton()).not.toBeNull()
  const reads = get.mock.calls.length
  await event(IDLE)
  expect(get).toHaveBeenCalledTimes(reads)
  expect(unknownButton()).toBeNull()
  expect(barPause()).not.toBeNull()
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
})

test('Settings has its own Retry for the unknown state', async () => {
  failGet()
  await mount(h(Loop))
  const retry = [...toggle()!.closest('[data-settings-row]')!.querySelectorAll('button')].find((b) => b.textContent === 'Retry')
  expect(retry).toBeDefined()
  get.mockImplementation(async () => PAUSED)
  await click(retry)
  expect(get).toHaveBeenCalledTimes(2)
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(text(toggle()!.closest('[data-settings-row]'))).not.toContain('State unknown')
})

test('an unknown state retries by itself after 2 s, 5 s, then every 15 s, and stops on success', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  expect(RETRY_DELAYS_MS).toEqual([2_000, 5_000, 15_000])
  failGet()
  await everything()
  expect(get).toHaveBeenCalledTimes(1)
  await SETTLE(1_999)
  expect(get).toHaveBeenCalledTimes(1)
  await SETTLE(1)
  expect(get).toHaveBeenCalledTimes(2)
  await SETTLE(4_999)
  expect(get).toHaveBeenCalledTimes(2)
  await SETTLE(1)
  expect(get).toHaveBeenCalledTimes(3)
  await SETTLE(14_999)
  expect(get).toHaveBeenCalledTimes(3)
  await SETTLE(1)
  expect(get).toHaveBeenCalledTimes(4)
  await SETTLE(15_000) // capped: the last step repeats
  expect(get).toHaveBeenCalledTimes(5)
  expect(unknownButton()).not.toBeNull()
  engine.state = PAUSED
  get.mockImplementation(async () => engine.state)
  await SETTLE(15_000)
  expect(get).toHaveBeenCalledTimes(6)
  expect(unknownButton()).toBeNull()
  expect(text(chip())).toBe('Automation paused · Resume')
  await SETTLE(120_000)
  expect(get).toHaveBeenCalledTimes(6)
})

test('the automatic retry stops when the last control unmounts', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  failGet()
  await everything()
  expect(get).toHaveBeenCalledTimes(1)
  for (const { root, host } of roots.splice(0)) {
    act(() => root.unmount())
    host.remove()
  }
  await SETTLE(60_000)
  expect(get).toHaveBeenCalledTimes(1)
})

test('a reconnect cancels the pending automatic retry and reads once itself', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  failGet()
  await everything()
  expect(get).toHaveBeenCalledTimes(1)
  await SETTLE(1_000)
  get.mockImplementation(async () => PAUSED)
  await reconnect()
  expect(get).toHaveBeenCalledTimes(2)
  expect(unknownButton()).toBeNull()
  await SETTLE(60_000)
  expect(get).toHaveBeenCalledTimes(2)
})

test('the phone line follows PauseAllChanged without a click, and back', async () => {
  layout.mobile = true
  const host = await mount(h(PhoneStatusLine))
  expect(barPause()).not.toBeNull()
  expect(chip()).toBeNull()
  await event(PAUSED)
  expect(set).not.toHaveBeenCalled()
  expect(barPause()).toBeNull()
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(host.textContent).not.toContain('ev/s')
  await event(IDLE)
  expect(barPause()).not.toBeNull()
  expect(chip()).toBeNull()
  expect(host.textContent).toContain('ev/s')
})

test('the routine chat intro box shows the paused banner above its textarea, while paused only', async () => {
  const host = await mount(h(RoutineChat, { session: null, onSession: vi.fn(), onClose: vi.fn() }))
  expect(host.textContent).not.toContain('Automation paused')
  await event(PAUSED)
  expect(text(banner())).toContain('Automation paused')
  const box = host.querySelector('textarea')!
  expect(banner()!.compareDocumentPosition(box) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  await click(bannerResume())
  expect(set).toHaveBeenCalledExactlyOnceWith(false)
  expect(banner()).toBeNull()
})

class Wire implements Transport {
  frames: { id: number; method: string; params: unknown[] }[] = []
  message: (t: string) => void = () => {}
  state: (s: ConnState, why?: DropReason) => void = () => {}
  connect() {
    return Promise.resolve()
  }
  send(t: string) {
    const f = JSON.parse(t) as { id: number; method: string; params: unknown[] }
    if (f.method === 'rpc.capabilities') this.message(JSON.stringify({ jsonrpc: '2.0', id: f.id, error: { code: -32601, message: 'legacy fixture' } }))
    else this.frames.push(f)
  }
  onMessage(cb: (t: string) => void) {
    this.message = cb
  }
  onState(cb: (s: ConnState, why?: DropReason) => void) {
    this.state = cb
  }
  reset() {}
  close() {}
}

test('makeApi sends pause_all_get with no params and pause_all_set with [paused] over the real client', async () => {
  vi.stubGlobal('indexedDB', new IDBFactory())
  sharedDiscoveryCache.reset()
  const t = new Wire()
  const client = new RpcClient(t)
  t.state('open')
  try {
    const wire = makeApi(client)
    const answer = async (method: string, result: unknown) => {
      await vi.waitFor(() => expect(t.frames.some((f) => f.method === method)).toBe(true))
      const f = t.frames.find((x) => x.method === method)!
      t.message(JSON.stringify({ jsonrpc: '2.0', id: f.id, result }))
      return f
    }
    const read = wire.pause_all_get()
    const got = await answer('pause_all_get', IDLE)
    expect(got.params).toEqual([])
    expect(await read).toEqual(IDLE)
    t.frames.length = 0
    const write = wire.pause_all_set(true)
    const put = await answer('pause_all_set', PAUSED)
    expect(put.params).toEqual([true])
    expect(await write).toEqual(PAUSED)
  } finally {
    client.close()
    vi.unstubAllGlobals()
  }
})

test('a refused pause shows the engine message inline and the state stays unpaused', async () => {
  engine.set = async () => {
    throw new Error('refused: a restart is in progress')
  }
  await everything()
  await click(barPause())
  await click(guard())
  // One refusal, shown where each control is: the popover, and the Settings row (mounted here as well).
  expect(popover()!.querySelector('[role="alert"]')!.textContent).toBe('refused: a restart is in progress')
  expect(alerts()).toEqual(['refused: a restart is in progress', 'refused: a restart is in progress'])
  expect(chip()).toBeNull()
  expect(banner()).toBeNull()
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  // The Settings switch is refused the same way: its row says so, and its switch stays where it was.
  await act(async () => document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
  set.mockClear()
  await click(toggle())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(alerts()).toEqual(['refused: a restart is in progress'])
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
})

test('a refused resume says why next to the chip and the banner, and stays paused', async () => {
  engine.state = PAUSED
  await mount(h(StatusBar), h(PauseAllBanner))
  engine.set = async () => {
    throw new Error('engine busy')
  }
  await click(chip())
  expect(alerts()).toEqual(['engine busy', 'engine busy'])
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(banner()).not.toBeNull()
})

test('an engine without the methods shows no control, no row, no banner and is never asked', async () => {
  for (const missing of METHODS) {
    st.connection.setState({ discovery: discovery(METHODS.filter((m) => m !== missing)) })
    engine.state = PAUSED
    await everything()
    expect(barPause()).toBeNull()
    expect(chip()).toBeNull()
    expect(toggle()).toBeNull()
    expect(banner()).toBeNull()
    expect(document.body.textContent).not.toContain('Master switch')
    expect(get).not.toHaveBeenCalled()
    for (const { root, host } of roots.splice(0)) {
      act(() => root.unmount())
      host.remove()
    }
  }
})

/** Unmount everything mounted so far (a scene is rebuilt per control below). */
const unmountAll = () => {
  for (const { root, host } of roots.splice(0)) {
    act(() => root.unmount())
    host.remove()
  }
}
const resetEngine = () => {
  engine.state = IDLE
  st.pauseAll.setState({ paused: false, sinceMs: null, setBy: null, pending: false, error: null, missing: false, unknown: false, retrying: false })
  set.mockClear()
}
/** Every control that can be pressed right now: buttons and switches, enabled. */
const controls = () => [...document.querySelectorAll<HTMLElement>('button, [role="switch"]')].filter((el) => !el.hasAttribute('disabled'))
const nameOf = (el: Element) => el.getAttribute('aria-label') ?? text(el) ?? ''

test('from unknown the bar popover offers Retry and Pause everything; Pause everything sends set(true) exactly once', async () => {
  failGet()
  await everything()
  expect(unknownButton()).not.toBeNull()
  await click(unknownButton())
  expect(text(popover())).toContain('Pause state unknown.')
  expect([...popover()!.querySelectorAll('button')].map((b) => text(b))).toEqual(['Retry', 'Pause everything'])
  expect(popoverButton('Pause everything')!.className).toContain('pointer-coarse:min-h-11')
  expect(popoverButton('Pause everything')!.className).toContain('destructive')
  expect(set).not.toHaveBeenCalled()
  await act(async () => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
  expect(popover()).toBeNull()
  expect(set).not.toHaveBeenCalled()
  await click(unknownButton())
  await click(popoverButton('Pause everything'))
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
})

test('from unknown the Settings switch is enabled and off, never mixed, shows Retry, and turning it on sends set(true) exactly once', async () => {
  failGet()
  await mount(h(Loop))
  const sw = toggle()!
  expect(sw.hasAttribute('disabled')).toBe(false)
  expect(sw.getAttribute('aria-checked')).toBe('false')
  const row = sw.closest('[data-settings-row]')!
  expect(text(row)).toContain('State unknown. The engine did not answer.')
  expect([...row.querySelectorAll('button')].some((b) => text(b) === 'Retry')).toBe(true)
  expect(set).not.toHaveBeenCalled()
  await click(sw)
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
})

test('from unknown no control offers Resume and nothing sends set(false), while every surface can still pause', async () => {
  let paused = 0
  for (const mobile of [false, true]) {
    layout.mobile = mobile
    for (let i = 0; ; i++) {
      resetEngine()
      failGet()
      await mount(mobile ? h(PhoneStatusLine) : h(StatusBar), h(Loop), h(PauseAllBanner))
      await openUnknown()
      expect(banner()).toBeNull()
      const all = controls()
      for (const el of all) expect(nameOf(el), 'no control is named Resume while unknown').not.toMatch(/resume/i)
      expect(popoverButton('Pause everything'), 'the popover can pause').toBeDefined()
      expect(toggle()!.hasAttribute('disabled'), 'the Settings switch can pause').toBe(false)
      const pressable = all.filter((el) => el !== unknownButton())
      if (i >= pressable.length) {
        unmountAll()
        break
      }
      // Press this one control; whatever it is, a write may only ever be set(true).
      await click(pressable[i])
      expect(set.mock.calls.every((c) => c[0] === true), `${nameOf(pressable[i]!)} must not resume`).toBe(true)
      paused += set.mock.calls.length
      unmountAll()
    }
  }
  expect(paused, 'some control paused').toBeGreaterThan(0)
})

test('the phone line unknown control opens the same popover and Pause everything sends set(true) once', async () => {
  layout.mobile = true
  failGet()
  const host = await mount(h(PhoneStatusLine))
  expect(text(unknownButton())).toBe('Pause state unknown')
  expect(barPause()).toBeNull()
  expect(host.textContent).toContain('ev/s')
  await click(unknownButton())
  expect(text(popover())).toContain('Pause state unknown.')
  expect([...popover()!.querySelectorAll('button')].map((b) => text(b))).toEqual(['Retry', 'Pause everything'])
  expect(popoverButton('Pause everything')!.className).toContain('pointer-coarse:min-h-11')
  await click(popoverButton('Pause everything'))
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(text(chip())).toBe('Automation paused · Resume')
})

test('the set(true) reply clears the unknown state on every control and the chip shows', async () => {
  failGet()
  await everything()
  await click(unknownButton())
  await click(popoverButton('Pause everything'))
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(unknownButton()).toBeNull()
  expect(popover()).toBeNull()
  expect(st.pauseAll.getState().unknown).toBe(false)
  expect(text(chip())).toBe('Automation paused · Resume')
  expect(statuses()).toContain('paused 14:59 from 333')
  expect(statuses()).not.toContain('Pause state unknown')
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(text(toggle()!.closest('[data-settings-row]'))).not.toContain('State unknown')
  expect(banner()).not.toBeNull()
})

test('the unknown state is announced by a status next to the control, present only while unknown', async () => {
  for (const mobile of [false, true]) {
    layout.mobile = mobile
    resetEngine()
    failGet()
    await mount(mobile ? h(PhoneStatusLine) : h(StatusBar))
    expect(statuses()).toEqual(['Pause state unknown'])
    const live = document.querySelector('[role="status"]')!
    expect(live.contains(unknownButton())).toBe(false)
    expect(live.querySelector('button')).toBeNull()
    await event(IDLE)
    expect(statuses()).toEqual([])
    unmountAll()
  }
})

test('the Resume chip name contains its visible text, and the live region does not repeat it', async () => {
  engine.state = PAUSED
  await mount(h(StatusBar))
  const label = chip()!.getAttribute('aria-label')!
  expect(label).toBe('Automation paused · Resume automation')
  expect(label).toContain(text(chip())!)
  expect(statuses().join(' ')).not.toContain('Automation paused')
})

test('Retry while a read is already in flight does not send a second pause_all_get', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  failGet()
  await everything()
  const slow = Promise.withResolvers<PauseAll>()
  get.mockImplementation(() => slow.promise)
  await SETTLE(2_000)
  expect(get).toHaveBeenCalledTimes(2)
  await retryFromPopover()
  expect(get).toHaveBeenCalledTimes(2)
  slow.resolve(PAUSED)
  await act(async () => void (await slow.promise))
  expect(text(chip())).toBe('Automation paused · Resume')
})

test('the Ask across notebooks dialog shows the paused banner above its question box, while paused only', async () => {
  await mount(h(AskDialog, { open: true, onOpenChange: vi.fn() }))
  const box = document.querySelector('textarea')!
  expect(box).not.toBeNull()
  expect(banner()).toBeNull()
  await event(PAUSED)
  expect(text(banner())).toContain('Automation paused')
  expect(banner()!.compareDocumentPosition(box) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  await event(IDLE)
  expect(banner()).toBeNull()
})

test('the task comment box shows the paused banner above its textarea for an agent-owned task, while paused', async () => {
  const task = (owner: object) => ({ id: 't1', owner, thread: null }) as unknown as Task
  const host = await mount(h(Thread, { task: task({ type: 'agent', name: 'bob' }) }))
  expect(banner()).toBeNull()
  await event(PAUSED)
  expect(text(banner())).toContain('Automation paused')
  expect(banner()!.compareDocumentPosition(host.querySelector('textarea')!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  await event(IDLE)
  expect(banner()).toBeNull()
  // A comment on a task the user owns wakes nobody: nothing to wait for, no banner.
  unmountAll()
  await mount(h(Thread, { task: task({ type: 'user' }) }))
  await event(PAUSED)
  expect(banner()).toBeNull()
})

test('a known-paused store whose reconnect re-read fails goes unknown: no Resume on the bar, the phone line or in Settings, and each control only ever pauses, once', async () => {
  const phone = () => h(MobileCtx.Provider, { value: true }, h(PhoneStatusLine))
  const scene = () => mount(h(StatusBar), phone(), h(Loop), h(PauseAllBanner))
  const unknowns = () => [...document.querySelectorAll<HTMLElement>('[data-pause-all="unknown"]')]
  /** (a) known paused on the bar, the phone line and in Settings, then (b) a reconnect whose (c) re-read is refused. */
  const goStale = async () => {
    resetEngine()
    engine.state = PAUSED
    get.mockImplementation(async () => engine.state)
    await scene()
    expect(named('button', 'Automation paused · Resume automation')).toHaveLength(2)
    expect(toggle()!.getAttribute('aria-checked')).toBe('true')
    expect(banner()).not.toBeNull()
    get.mockImplementation(async () => {
      throw new RpcError(-32000, 'engine busy')
    })
    const reads = get.mock.calls.length
    await reconnect()
    expect(get.mock.calls.length, 'the reconnect read again').toBe(reads + 1)
  }

  const expectNoResume = () => {
    expect(unknowns(), 'the bar and the phone line both read unknown').toHaveLength(2)
    expect(chip()).toBeNull()
    expect(banner()).toBeNull()
    expect(toggle()!.getAttribute('aria-checked')).toBe('false')
    expect(toggle()!.hasAttribute('disabled')).toBe(false)
    for (const el of controls()) expect(nameOf(el), 'no control is named Resume while unknown').not.toMatch(/resume/i)
  }

  // Settings
  await goStale()
  expectNoResume()
  expect(set).not.toHaveBeenCalled()
  await click(toggle())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  unmountAll()

  // The bar's popover, then the phone line's.
  for (const which of [0, 1]) {
    await goStale()
    expectNoResume()
    await click(unknowns()[which])
    expect([...popover()!.querySelectorAll('button')].map((b) => text(b)), 'the popover offers Retry and Pause only').toEqual(['Retry', 'Pause everything'])
    expect(set).not.toHaveBeenCalled()
    await click(popoverButton('Pause everything'))
    expect(set).toHaveBeenCalledExactlyOnceWith(true)
    unmountAll()
  }
})
