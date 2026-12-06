import '../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { PauseAllBanner } from '@/components/chat/PauseAllBanner'
import { Loop } from '@/components/settings/Loop'
import type * as Rpc from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import { useNotices } from '@/store/notices'
import { dispatch } from '@/store/sessions'
import type { PauseAll } from '@/store/pause-all'
import { PhoneStatusLine } from './PhoneStatusLine'
import { StatusBar } from './StatusBar'

notifyManager.setScheduler(queueMicrotask)

// The master kill switch end to end, against a mocked engine: `pause_all_get() -> PauseAll`, `pause_all_set(paused)`
// (idempotent) and the `PauseAllChanged` event on the agent events topic. Nothing here can reach a real engine.
const layout = vi.hoisted(() => ({ mobile: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => layout.mobile }))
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
  engine.state = IDLE
  engine.set = flip
  get.mockClear()
  set.mockClear()
  useNotices.getState().clear()
  useEventRate.getState().reset()
  st.pauseAll.setState({ paused: false, sinceMs: null, setBy: null, pending: false, error: null, missing: false })
  st.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: null, api, client: { generation: 1, retryNow: vi.fn() } as unknown as RpcClient, discovery: discovery(METHODS) })
  st.approvals.setState({ pending: [] })
  st.asks.setState({ pending: [] })
  st.secretRequests.setState({ pending: [] })
  layout.mobile = false
})
afterEach(() => {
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

const barPause = () => document.querySelector<HTMLButtonElement>('[data-pause-all="pause"]')
const chip = () => document.querySelector<HTMLElement>('[data-pause-all="paused"]')
const popover = () => document.querySelector<HTMLElement>('[data-pause-all-popover]')
const guard = () => [...(popover()?.querySelectorAll('button') ?? [])].find((b) => b.textContent === 'Pause everything')
const toggle = () => document.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Pause everything"]')
const banner = () => document.querySelector<HTMLElement>('[data-pause-all-banner]')
const alerts = () => [...document.querySelectorAll('[role="alert"]')].map((a) => a.textContent)
const click = (el: Element | null | undefined) => act(async () => void (el as HTMLElement).click())
const text = (el: Element | null) => el?.textContent?.replace(/\s+/g, ' ').trim()
/** The engine's event, through the real dispatcher (the active engine's stream). */
const event = (p: PauseAll) =>
  act(async () => dispatch([{ key: 'agent.events@1', event: { type: 'PauseAllChanged', paused: p.paused, since_ms: p.since_ms, set_by: p.set_by } }] as never))

test('the bar control opens the guard popover and only its button pauses; Escape closes it; the Settings switch pauses and resumes', async () => {
  await everything()
  expect(barPause()!.getAttribute('aria-label')).toBe('Pause everything')
  expect(chip()).toBeNull()
  expect(banner()).toBeNull()
  await click(barPause())
  expect(set).not.toHaveBeenCalled()
  expect(text(popover())).toContain('Stop every agent on all your machines?')
  await act(async () => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
  expect(popover()).toBeNull()
  expect(set).not.toHaveBeenCalled()
  await click(barPause())
  await click(guard())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(text(chip())).toBe('Everything paused · Resume')

  set.mockClear()
  await click(chip()!.querySelector('button'))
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
  expect(text(row)).toContain('Stops every agent, subagent and agent job on all your machines until you resume. Your own terminals keep running, and messages you send wait.')
  expect(document.querySelector('[data-settings-row]')).toBe(row)
})

test('a PauseAllChanged event flips the bar, the Settings switch and the chat banner without a click, and back', async () => {
  await everything()
  await event(PAUSED)
  expect(set).not.toHaveBeenCalled()
  expect(barPause()).toBeNull()
  expect(text(chip())).toBe('Everything paused · Resume')
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(text(banner())).toContain('Everything is paused. Messages you send wait until you resume.')
  await event(IDLE)
  expect(barPause()).not.toBeNull()
  expect(chip()).toBeNull()
  expect(toggle()!.getAttribute('aria-checked')).toBe('false')
  expect(banner()).toBeNull()
})

test('paused: the desktop bar says Everything paused · Resume, tinted, and its title says when and where', async () => {
  engine.state = PAUSED
  const host = await mount(h(StatusBar))
  expect(text(chip())).toBe('Everything paused · Resume')
  expect(chip()!.getAttribute('role')).toBe('status')
  expect(chip()!.querySelector('button')!.title).toContain('paused 14:59 from 333')
  const bar = host.querySelector<HTMLElement>('[data-status-bar]')!
  expect(bar.dataset.paused).toBe('true')
  expect(bar.style.backgroundImage).toContain('--share-amber')
})

test('paused: the phone line shows the chip in place of the rate; Resume there resumes', async () => {
  layout.mobile = true
  engine.state = PAUSED
  const host = await mount(h(PhoneStatusLine))
  expect(text(chip())).toBe('Everything paused · Resume')
  expect(host.textContent).not.toContain('ev/s')
  await click(chip()!.querySelector('button'))
  expect(set).toHaveBeenCalledExactlyOnceWith(false)
  expect(chip()).toBeNull()
  expect(host.textContent).toContain('ev/s')
  expect(barPause()!.getAttribute('aria-label')).toBe('Pause everything')
})

test('the phone line has the same guarded Pause button', async () => {
  layout.mobile = true
  await mount(h(PhoneStatusLine))
  await click(barPause())
  expect(set).not.toHaveBeenCalled()
  expect(guard()!.className).toContain('pointer-coarse:min-h-11')
  await click(guard())
  expect(set).toHaveBeenCalledExactlyOnceWith(true)
  expect(text(chip())).toBe('Everything paused · Resume')
})

test('the chat shows the banner while paused, and its Resume resumes', async () => {
  engine.state = PAUSED
  await mount(h(PauseAllBanner))
  expect(text(banner())).toContain('Everything is paused')
  await click([...banner()!.querySelectorAll('button')].find((b) => b.textContent === 'Resume'))
  expect(set).toHaveBeenCalledExactlyOnceWith(false)
  expect(banner()).toBeNull()
})

test('a reconnect reads pause_all_get again: a flip made while disconnected shows after it', async () => {
  await everything()
  expect(get).toHaveBeenCalledTimes(1)
  expect(barPause()).not.toBeNull()
  await act(async () => st.connection.setState({ state: 'reconnecting' }))
  engine.state = PAUSED
  expect(chip()).toBeNull()
  await act(async () => st.connection.setState({ state: 'open' }))
  expect(get).toHaveBeenCalledTimes(2)
  expect(text(chip())).toBe('Everything paused · Resume')
  expect(toggle()!.getAttribute('aria-checked')).toBe('true')
  expect(banner()).not.toBeNull()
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
  await click(chip()!.querySelector('button'))
  expect(alerts()).toEqual(['engine busy', 'engine busy'])
  expect(text(chip())).toBe('Everything paused · Resume')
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
