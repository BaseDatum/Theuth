import '../settings/test-dom'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useAnimations } from '@/lib/animations'
import { notify } from '@/lib/notify'
import { useEngines } from '@/link/engines'
import { useOutbox } from '@/lib/outbox'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import { useNotices } from '@/store/notices'
import { useUpdateWindow } from '@/store/update-window'
import { ATTENTION_KEY } from '@/components/hud/queries'
import { SPARK_COMPACT_W, SPARK_FULL_W, SPARK_H, dotOf, smoothBuckets, sparkPath } from './model'
import { PhoneStatusLine } from './PhoneStatusLine'
import { StatusBar } from './StatusBar'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))
const layout = vi.hoisted(() => ({ mobile: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => layout.mobile }))

const st = scope('local')
const retryNow = vi.fn()

beforeEach(() => {
  useNotices.getState().clear()
  useEventRate.getState().reset()
  st.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: null, client: { retryNow } as unknown as RpcClient })
  st.approvals.setState({ pending: [] })
  st.asks.setState({ pending: [] })
  st.secretRequests.setState({ pending: [] })
  st.qc.removeQueries({ queryKey: ATTENTION_KEY })
  navigate.mockClear()
  retryNow.mockClear()
  layout.mobile = false
})
afterEach(() => {
  document.body.innerHTML = ''
  vi.useRealTimers()
})

const mount = async (el: ReactElement = h(StatusBar)) => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(el))
  return { host, root, bar: () => host.querySelector<HTMLElement>('[data-status-bar]')! }
}
const dot = (host: HTMLElement) => host.querySelector<HTMLElement>('.status-dot')!
const button = (host: ParentNode, text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent?.includes(text))!
const pending = (n: number) => Array.from({ length: n }, (_, i) => ({ id: `p${i}`, session: 's1' })) as never[]

test('the dot matrix: connection and needs-you only', () => {
  expect(dotOf('open', 0, 12)).toEqual({ tone: 'ok', pulse: true })
  expect(dotOf('open', 0, 0)).toEqual({ tone: 'ok', pulse: false })
  expect(dotOf('open', 2, 12)).toEqual({ tone: 'attn', pulse: false })
  expect(dotOf('connecting', 0, 0)).toEqual({ tone: 'idle', pulse: true })
  expect(dotOf('reconnecting', 3, 50)).toEqual({ tone: 'down', pulse: false })
  expect(dotOf('closed', 0, 0)).toEqual({ tone: 'down', pulse: false })
})

test('open: malachite, the warning blue with needs-you; an error notice never turns it carnelian', async () => {
  const { host, root } = await mount()
  expect(dot(host).dataset.tone).toBe('ok')
  await act(async () => void notify.error('boom'))
  expect(dot(host).dataset.tone).toBe('ok')
  await act(async () => st.approvals.setState({ pending: pending(2) }))
  await act(async () => st.asks.setState({ pending: pending(1) }))
  expect(dot(host).dataset.tone).toBe('attn')
  await act(async () => root.unmount())
})

test('reconnecting: carnelian, "<engine> disconnected", the countdown and Retry now; the rate reads –', async () => {
  vi.useFakeTimers()
  try {
    const { host, root, bar } = await mount()
    await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 3_000, attempt: 2, info: { name: 'Studio' } as never }))
    expect(dot(host).dataset.tone).toBe('down')
    expect(bar().textContent).toContain('Studio disconnected')
    expect(bar().textContent).toContain('Reconnecting in 3s · attempt 2 · Retry now')
    expect(bar().textContent).toContain('– ev/s')
    await act(async () => void vi.advanceTimersByTime(1_000))
    expect(bar().textContent).toContain('Reconnecting in 2s')
    await act(async () => button(host, 'Retry now').click())
    expect(retryNow).toHaveBeenCalledOnce()
    await act(async () => root.unmount())
  } finally {
    vi.useRealTimers()
  }
})

test('an update window for the active engine: reconnecting reads as updating, not disconnected, until the window runs out', async () => {
  vi.useFakeTimers()
  try {
    const { host, root, bar } = await mount()
    useUpdateWindow.getState().begin('', '2.44.1', '2.44.2', Date.now() + 5_000, { engine: 'local', name: 'Studio' })
    await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 3_000, attempt: 1, info: { name: 'Studio' } as never }))
    expect(bar().textContent).toContain('Studio updating')
    expect(bar().textContent).not.toContain('disconnected')
    expect(bar().textContent).not.toContain('Reconnecting')
    expect(dot(host).dataset.tone).not.toBe('down')
    await act(async () => void vi.advanceTimersByTime(6_000))
    expect(bar().textContent).toContain('Studio disconnected')
    await act(async () => root.unmount())
  } finally {
    useUpdateWindow.setState({ windows: {} })
    vi.useRealTimers()
  }
})

test('the status line is the whole connection signal: reconnecting, then connected again, with what waits in between', async () => {
  vi.useFakeTimers()
  try {
    const { host, root, bar } = await mount()
    await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 3_000, attempt: 1, info: { name: 'Studio' } as never }))
    expect(dot(host).dataset.tone).toBe('down')
    expect(bar().textContent).toContain('Studio disconnected')
    expect(bar().textContent).not.toContain('queued')
    // A write made meanwhile waits for the connection and the bar says so.
    await act(async () => useOutbox.setState({ held: [{ id: 'q1', key: 's1', text: 'hello' }, { id: 'q2', key: 's1', text: 'again' }] }))
    expect(bar().textContent).toContain('2 queued')
    await act(async () => st.connection.getState().setConnState('open'))
    await act(async () => useOutbox.setState({ held: [] }))
    expect(dot(host).dataset.tone).toBe('ok')
    expect(bar().textContent).toContain('Studio')
    expect(bar().textContent).not.toContain('disconnected')
    expect(bar().textContent).not.toContain('Reconnecting')
    expect(bar().textContent).not.toContain('queued')
    await act(async () => root.unmount())
  } finally {
    vi.useRealTimers()
  }
})

test('the slot shows the newest notice with its action; acting dismisses it', async () => {
  vi.useFakeTimers()
  try {
    const onClick = vi.fn()
    const { host, root, bar } = await mount()
    await act(async () => void notify('first'))
    await act(async () => void notify.success('Saved as a note', { action: { label: 'Open', onClick } }))
    const slot = host.querySelector<HTMLElement>('[data-notice-slot]')!
    expect(slot.textContent).toContain('done')
    expect(slot.textContent).toContain('Saved as a note')
    expect(slot.textContent).not.toContain('first')
    await act(async () => button(slot, 'Open').click())
    expect(onClick).toHaveBeenCalledOnce()
    expect(useNotices.getState().current).toBeNull()
    // It fades out, then leaves the slot.
    expect(host.querySelector('[data-notice-slot]')!.className).toContain('opacity-0')
    await act(async () => void vi.advanceTimersByTime(250))
    expect(bar().textContent).not.toContain('Saved as a note')
    await act(async () => root.unmount())
  } finally {
    vi.useRealTimers()
  }
})

test('needs-you badge counts approvals, asks and secrets, and opens the inbox', async () => {
  const { host, root, bar } = await mount()
  expect(bar().textContent).not.toContain('need you')
  await act(async () => {
    st.approvals.setState({ pending: pending(1) })
    st.asks.setState({ pending: pending(1) })
    st.secretRequests.setState({ pending: pending(1) })
  })
  expect(bar().textContent).toContain('3 need you')
  await act(async () => button(host, 'need you').click())
  expect(navigate).toHaveBeenCalledWith({ to: '/attention', search: true })
  // Live state, not a notice: it leaves the moment nothing waits.
  await act(async () => {
    st.approvals.setState({ pending: [] })
    st.asks.setState({ pending: [] })
    st.secretRequests.setState({ pending: [] })
  })
  expect(bar().textContent).not.toContain('need you')
  await act(async () => root.unmount())
})

test('Design 248: needs-you counts lane 1 (stopped) items only when the attention list is cached', async () => {
  const { host, root, bar } = await mount()
  await act(async () => {
    st.qc.setQueryData(ATTENTION_KEY, [
      { id: 'approval:1', kind: 'approval', lane: 'stopped' },
      { id: 'ask:2', kind: 'ask', lane: 'stopped' },
      { id: 'review:3', kind: 'review', lane: 'when_you_can' },
      { id: 'finished:4', kind: 'finished', lane: 'digest' },
    ])
  })
  expect(bar().textContent).toContain('2 need you')
  expect(dot(host).dataset.tone).toBe('attn')
  await act(async () => {
    st.qc.setQueryData(ATTENTION_KEY, [
      { id: 'review:3', kind: 'review', lane: 'when_you_can' },
      { id: 'finished:4', kind: 'finished', lane: 'digest' },
    ])
  })
  expect(bar().textContent).not.toContain('need you')
  expect(dot(host).dataset.tone).toBe('ok')
  await act(async () => root.unmount())
})

test('the rate reads the mean of the last two seconds', async () => {
  const { root, bar } = await mount()
  await act(async () => useEventRate.setState({ buckets: [...Array(28).fill(0), 1_400, 1_598] }))
  expect(bar().textContent).toContain('1.5k ev/s')
  await act(async () => root.unmount())
})

test('the unread-error chip opens the history, which reads them', async () => {
  const { host, root } = await mount()
  await act(async () => void notify.error('Could not register ⌥Space'))
  await act(async () => void notify('later'))
  const chip = host.querySelector<HTMLButtonElement>('button[aria-label="1 unread errors"]')!
  expect(chip.textContent).toBe('● 1')
  await act(async () => chip.click())
  const popover = document.querySelector<HTMLElement>('[data-notice-popover]')!
  expect(popover.textContent).toContain('Recent')
  expect(popover.textContent).toContain('Could not register ⌥Space')
  expect(useNotices.getState().unreadErrors).toBe(0)
  expect(host.querySelector('button[aria-label$="unread errors"]')).toBeNull()
  await act(async () => root.unmount())
})

const slotText = (host: HTMLElement) => host.querySelector('[data-notice-slot]')?.textContent ?? ''

test('the bar\'s clock expires a notice on time, and a superseded one never comes back', async () => {
  vi.useFakeTimers()
  const { host, root } = await mount()
  await act(async () => void notify.loading('Downloading speech models… 40%', { id: 'models' }))
  // Same id updates in place: the slot keeps its element (no replayed slide).
  const el = host.querySelector('[data-notice-slot]')
  await act(async () => void notify.loading('Downloading speech models… 41%', { id: 'models' }))
  expect(host.querySelector('[data-notice-slot]')).toBe(el)
  expect(slotText(host)).toContain('41%')
  await act(async () => void notify('cancelled 2 sessions'))
  expect(slotText(host)).toContain('cancelled 2 sessions')
  await act(async () => void vi.advanceTimersByTime(3_999))
  expect(slotText(host)).toContain('cancelled 2 sessions')
  await act(async () => void vi.advanceTimersByTime(1))
  // The fade, then an empty slot.
  await act(async () => void vi.advanceTimersByTime(250))
  expect(slotText(host)).toBe('')
  await act(async () => root.unmount())
})

test('an error leaves the slot after 8 s and stays in history; the unread chip keeps count', async () => {
  vi.useFakeTimers()
  const { host, root } = await mount()
  await act(async () => void notify.error('not connected'))
  await act(async () => void vi.advanceTimersByTime(7_999))
  expect(slotText(host)).toContain('not connected')
  await act(async () => void vi.advanceTimersByTime(251))
  expect(slotText(host)).toBe('')
  expect(host.querySelector('button[aria-label="1 unread errors"]')).not.toBeNull()
  expect(useNotices.getState().history[0]?.text).toBe('not connected')
  await act(async () => root.unmount())
})

test('live: frames still arriving overrule a stale "reconnecting"; silence for 5 s shows it', async () => {
  vi.useFakeTimers()
  const client = { retryNow, lastRx: Date.now() }
  const { host, root, bar } = await mount()
  await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 3_000, attempt: 1, info: { name: 'Studio' } as never, client: client as unknown as RpcClient }))
  expect(dot(host).dataset.tone).toBe('ok')
  expect(bar().textContent).not.toContain('disconnected')
  expect(bar().querySelector('[data-reconnect]')).toBeNull()
  // Messages keep flowing: still connected.
  for (let i = 0; i < 8; i++) {
    client.lastRx = Date.now()
    await act(async () => void vi.advanceTimersByTime(1_000))
  }
  expect(bar().textContent).not.toContain('disconnected')
  // Silence: within a second of the 5 s mark the client's word stands.
  for (let i = 0; i < 5; i++) await act(async () => void vi.advanceTimersByTime(1_000))
  expect(dot(host).dataset.tone).toBe('down')
  expect(bar().textContent).toContain('Studio disconnected')
  expect(bar().querySelector('[data-reconnect]')).not.toBeNull()
  await act(async () => root.unmount())
})

test('live on the phone: a stale "reconnecting" with traffic reads the rate, not offline', async () => {
  vi.useFakeTimers()
  layout.mobile = true
  await act(async () => useEventRate.setState({ buckets: [...Array(28).fill(0), 40, 40] }))
  const { host, root } = await mount(h(PhoneStatusLine))
  await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: null, attempt: 1, client: { retryNow, lastRx: Date.now() } as unknown as RpcClient }))
  expect(host.querySelector('[data-phone-status]')!.textContent).toBe('40 ev/s')
  await act(async () => root.unmount())
})

test('× on an offer runs its cancel, then dismisses it for good (the OnboardingHost shape)', async () => {
  const start = vi.fn()
  const later = vi.fn()
  const { host, root } = await mount()
  await act(async () => void notify('Take the two-minute tour?', { duration: Infinity, action: { label: 'Start', onClick: start }, cancel: { label: 'Not now', onClick: later } }))
  await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label="Not now"]')!.click())
  expect(later).toHaveBeenCalledOnce()
  expect(start).not.toHaveBeenCalled()
  expect(useNotices.getState().current).toBeNull()
  expect(useNotices.getState().history[0]?.dismissed).toBe(true)
  await act(async () => void notify('later'))
  useNotices.getState().expire(Date.now() + 4_000)
  expect(useNotices.getState().current).toBeNull()
  await act(async () => root.unmount())
})

test('down: a current notice keeps the slot with the countdown after it; no deadline reads "Reconnecting…"', async () => {
  const { host, root, bar } = await mount()
  await act(async () => void notify.error('Voice key: another app holds this chord'))
  await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 5_000, attempt: 1 }))
  expect(slotText(host)).toContain('Voice key: another app holds this chord')
  expect(bar().querySelector('[data-reconnect]')!.textContent).toMatch(/^Reconnecting in [45]s · attempt 1 · Retry now$/)
  await act(async () => st.connection.setState({ state: 'closed', retryAt: null, attempt: 0 }))
  expect(bar().querySelector('[data-reconnect]')!.textContent).toBe('Reconnecting…')
  expect(bar().textContent).not.toContain('Retry now')
  expect(bar().textContent).toContain('– ev/s')
  await act(async () => root.unmount())
})

test('the guest bar is notices only', async () => {
  const { host, root, bar } = await mount(h(StatusBar, { guest: true }))
  await act(async () => void notify('You can now only view this document'))
  expect(slotText(host)).toContain('You can now only view this document')
  expect(bar().querySelector('.status-dot')).toBeNull()
  expect(bar().textContent).not.toContain('ev/s')
  await act(async () => root.unmount())
})

test('cold launch connecting to a paired mesh shows mesh connecting state in StatusBar and PhoneStatusLine, then transitions to open', async () => {
  const mesh = { id: 'mesh-1', name: 'relay-node', meshName: 'Home Mesh', relayHost: 'relay.example', secure: true, pairedAt: 1, lastSeen: 0, order: 0, kind: 'mesh' as const }
  const prevEngines = useEngines.getState()
  try {
    useEngines.setState({ engines: [mesh], active: mesh.id, hydrated: true })
    const meshScope = scope(mesh.id)
    meshScope.connection.setState({ state: 'connecting', info: null, retryAt: null, attempt: 0, client: { retryNow } as unknown as RpcClient })

    const desktop = await mount(h(StatusBar))
    expect(dot(desktop.host).dataset.tone).toBe('idle')
    expect(dot(desktop.host).dataset.pulse).toBe('true')
    expect(desktop.bar().textContent).toContain('Home Mesh connecting…')
    await act(async () => meshScope.connection.setState({ state: 'open', info: { name: 'Home Mesh' } as never }))
    expect(dot(desktop.host).dataset.tone).toBe('ok')
    expect(desktop.bar().textContent).toContain('Home Mesh')
    expect(desktop.bar().textContent).not.toContain('connecting…')
    await act(async () => desktop.root.unmount())

    layout.mobile = true
    meshScope.connection.setState({ state: 'connecting', info: null, retryAt: null, attempt: 0, client: { retryNow } as unknown as RpcClient })
    const phone = await mount(h(PhoneStatusLine))
    const line = () => phone.host.querySelector<HTMLElement>('[data-phone-status]')!
    expect(line().querySelector<HTMLElement>('.status-dot')!.dataset.tone).toBe('idle')
    expect(line().textContent).toBe('connecting…')
    await act(async () => meshScope.connection.setState({ state: 'open', info: { name: 'Home Mesh' } as never }))
    expect(line().querySelector<HTMLElement>('.status-dot')!.dataset.tone).toBe('ok')
    expect(line().textContent).toContain('ev/s')
    await act(async () => phone.root.unmount())
  } finally {
    useEngines.setState({ engines: prevEngines.engines, active: prevEngines.active, hydrated: prevEngines.hydrated })
  }
})

test('the phone gets the line, never the bar: rate, then a notice, then offline', async () => {
  vi.useFakeTimers()
  layout.mobile = true
  await act(async () => useEventRate.setState({ buckets: [...Array(28).fill(0), 1_500, 1_500] }))
  const { host, root } = await mount(h('div', null, h(StatusBar), h(PhoneStatusLine)))
  const line = () => host.querySelector<HTMLElement>('[data-phone-status]')!
  expect(host.querySelector('[data-status-bar]')).toBeNull()
  expect(line().textContent).toBe('1.5k ev/s')
  expect(line().querySelector('.status-dot')!.className).toContain('size-[5px]')
  await act(async () => void notify.success('Saved as a note'))
  expect(line().textContent).toBe('Saved as a note')
  await act(async () => void notify.dismiss())
  await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 2_500, attempt: 1 }))
  // The notice fades for 200 ms before the line returns.
  await act(async () => void vi.advanceTimersByTime(250))
  expect(line().textContent).toBe('offline · retry 3s')
  await act(async () => root.unmount())
})

test('tapping the phone line opens the sheet: engine, rate, needs-you and the history, read', async () => {
  layout.mobile = true
  st.connection.setState({ info: { name: 'Studio' } as never })
  st.approvals.setState({ pending: pending(2) })
  const { host, root } = await mount(h(PhoneStatusLine))
  await act(async () => void notify.error('boom'))
  expect(useNotices.getState().unreadErrors).toBe(1)
  await act(async () => host.querySelector<HTMLButtonElement>('[data-phone-status]')!.click())
  const sheet = document.querySelector<HTMLElement>('[data-notice-popover]')!
  expect(sheet.textContent).toContain('Studio')
  expect(sheet.textContent).toContain('2 need you')
  expect(sheet.textContent).toContain('Recent')
  expect(sheet.textContent).toContain('boom')
  expect(useNotices.getState().unreadErrors).toBe(0)
  await act(async () => root.unmount())
})

test('idle, the bar does not re-render every second; a reconnect countdown does; a hidden window skips the tick', async () => {
  vi.useFakeTimers()
  try {
    const parts = await import('./parts')
    let renders = 0
    const Probe = () => {
      parts.useStatusClock()
      renders++
      return null
    }
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    await act(async () => root.render(h(Probe)))
    const settled = renders
    for (let i = 0; i < 5; i++) await act(async () => void vi.advanceTimersByTime(1_000))
    expect(renders).toBe(settled)
    await act(async () => st.connection.setState({ state: 'reconnecting', retryAt: Date.now() + 10_000 }))
    const counting = renders
    // One act per second: React batches the updates of one act into one render.
    for (let i = 0; i < 3; i++) await act(async () => void vi.advanceTimersByTime(1_000))
    expect(renders - counting).toBeGreaterThanOrEqual(3)
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' })
    const hidden = renders
    for (let i = 0; i < 3; i++) await act(async () => void vi.advanceTimersByTime(1_000))
    expect(renders).toBe(hidden)
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' })
    await act(async () => root.unmount())
  } finally {
    vi.useRealTimers()
  }
})

test('sparkline: smoothed cubic path stretches to 4x idle, snaps back on notice (Plucked Cord), and obeys Appearance › Animations', async () => {
  const sm = smoothBuckets([0, 100, 0])
  expect(sm[0]).toBe(0)
  expect(sm[1]).toBeCloseTo(56, 6)
  expect(sm[2]).toBe(0)
  const rest = sparkPath([0, 20, 80, 30, 10], SPARK_FULL_W, SPARK_H)
  expect(rest.line).toContain(' C ')
  expect(rest.fill).toContain(' Z')
  const snapped = sparkPath([0, 20, 80, 30, 10], 110, SPARK_H, { age: 0.08, dir: -1 })
  expect(snapped.line).not.toBe(sparkPath([0, 20, 80, 30, 10], 110, SPARK_H).line)

  // With Animations off, width snaps immediately without running RAF.
  useAnimations.getState().setEnabled(false)
  try {
    const { host, root } = await mount()
    const svg = () => host.querySelector<SVGSVGElement>('[data-sparkline]')!
    expect(Number(svg().getAttribute('width'))).toBe(SPARK_FULL_W)
    expect(svg().getAttribute('data-compact')).toBeNull()

    await act(async () => void notify.success('Merged fix'))
    expect(svg().getAttribute('data-compact')).toBe('true')
    expect(Number(svg().getAttribute('width'))).toBe(SPARK_COMPACT_W)

    await act(async () => void notify.dismiss())
    expect(svg().getAttribute('data-compact')).toBeNull()
    expect(Number(svg().getAttribute('width'))).toBe(SPARK_FULL_W)
    await act(async () => root.unmount())
  } finally {
    useAnimations.getState().setEnabled(true)
  }

  // With Animations on, RAF drives the Plucked Cord spring from 184 → 46 and settles cleanly.
  vi.useFakeTimers()
  try {
    const { host, root } = await mount()
    const svg = () => host.querySelector<SVGSVGElement>('[data-sparkline]')!
    expect(Number(svg().getAttribute('width'))).toBe(SPARK_FULL_W)

    await act(async () => void notify.info('Compacted context'))
    expect(svg().getAttribute('data-compact')).toBe('true')
    await act(async () => void vi.advanceTimersByTime(100))
    const mid = Number(svg().getAttribute('width'))
    expect(mid).toBeLessThan(SPARK_FULL_W)
    await act(async () => void vi.advanceTimersByTime(1_500))
    expect(Math.round(Number(svg().getAttribute('width')))).toBe(SPARK_COMPACT_W)

    await act(async () => void notify.dismiss())
    await act(async () => void vi.advanceTimersByTime(1_500))
    expect(Math.round(Number(svg().getAttribute('width')))).toBe(SPARK_FULL_W)
    await act(async () => root.unmount())
  } finally {
    vi.useRealTimers()
  }
})
