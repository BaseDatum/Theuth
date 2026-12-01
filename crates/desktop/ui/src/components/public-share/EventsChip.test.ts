import '@/components/settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useAnimations } from '@/lib/animations'
import type { EndpointView, ReceiverView } from '@/rpc/bindings/method.webhooks.output'
import { useConnection } from '@/store/connection'
import { eventsChipModel, formatLastDelivery, shortenEndpointPath, useEventsStatus } from '@/store/events-status'
import { EventsChipView } from './EventsChip'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))

const makeReceiver = (over: Partial<ReceiverView> = {}): ReceiverView => ({
  host: 'events.sky.tun.zip',
  url: 'https://events.sky.tun.zip',
  engine: 'studio',
  state: 'live',
  share_id: 'sh_1',
  bytes: 1024,
  ...over,
})

const makeEndpoint = (over: Partial<EndpointView> = {}): EndpointView => ({
  name: 'github',
  id: 'k7Qx2mPa9rTe4vWb',
  url: 'https://events.sky.tun.zip/k7Qx2mPa9rTe4vWb',
  scheme: 'github',
  secret: 'events.github',
  enabled: true,
  note: '',
  sha256: 'a'.repeat(64),
  approval: 'approved',
  approved_at: '2026-12-01T00:00:00Z',
  approved_via: 'desktop',
  error: null,
  counters: { accepted: 212, rejected: {}, bytes: 4096, last_ms: Date.now() - 120_000 },
  ...over,
})

let root: Root | undefined
beforeEach(() => {
  useEventsStatus.getState().reset()
  useConnection.setState({ api: null })
  useAnimations.setState({ enabled: true })
  navigate.mockClear()
})
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  document.body.innerHTML = ''
})

async function mount() {
  const el = document.createElement('div')
  document.body.append(el)
  root = createRoot(el)
  await act(async () => root!.render(h(EventsChipView)))
}

const chip = () => document.querySelector<HTMLButtonElement>('[data-events-chip]')
const dot = () => document.querySelector<HTMLElement>('[data-events-dot]')
const pop = () => document.querySelector<HTMLElement>('[data-events-popover]')

test('pure model helpers: shortenEndpointPath, formatLastDelivery, eventsChipModel', () => {
  expect(shortenEndpointPath('k7Qx2mPa9rTe4vWb')).toBe('/k7Qx…vWb')
  expect(shortenEndpointPath('short123')).toBe('/short123')
  expect(shortenEndpointPath('')).toBe('')

  const now = 10_000_000
  expect(formatLastDelivery(null, now)).toBeNull()
  expect(formatLastDelivery(now - 20_000, now)).toBe('just now')
  expect(formatLastDelivery(now - 120_000, now)).toBe('2m')
  expect(formatLastDelivery(now - 3_600_000, now)).toBe('1h')
  expect(formatLastDelivery(now - 2 * 86_400_000, now)).toBe('2d')

  expect(eventsChipModel(null, [makeEndpoint()])).toBeNull()
  expect(eventsChipModel(makeReceiver({ state: 'stopped' }), [makeEndpoint()])).toBeNull()
  expect(eventsChipModel(makeReceiver({ state: 'none' }), [])).toBeNull()
  expect(eventsChipModel(makeReceiver({ state: 'live' }), [])).toMatchObject({
    host: 'events.sky.tun.zip',
    pendingCount: 0,
    tone: 'ok',
    pendingLabel: null,
    endpoints: [],
  })
  expect(eventsChipModel(makeReceiver({ state: 'pending' }), [])).toMatchObject({
    host: 'events.sky.tun.zip',
    tone: 'ok',
    endpoints: [],
  })
  expect(eventsChipModel(makeReceiver(), [makeEndpoint()])).toMatchObject({
    host: 'events.sky.tun.zip',
    pendingCount: 0,
    tone: 'ok',
    pendingLabel: null,
  })
  expect(
    eventsChipModel(makeReceiver(), [
      makeEndpoint({ counters: { accepted: 1, rejected: { unauthorized: 3 }, bytes: 10, last_ms: null } }),
      makeEndpoint({ name: 'linear', approval: 'pending' }),
    ]),
  ).toMatchObject({
    pendingCount: 1,
    rejectedTotal: 3,
    tone: 'amber',
    pendingLabel: '1 to approve',
  })
})

test('zero-endpoint live receiver shows chip with "No endpoints yet" popover and Turn off hides it', async () => {
  const disable = vi.fn(async () => makeReceiver({ state: 'stopped' }))
  useConnection.setState({ api: { events_receiver_disable: disable } as never })
  await mount()
  expect(chip()).toBeNull()

  // Live receiver with zero endpoints -> chip is shown.
  await act(async () => useEventsStatus.getState().replace(makeReceiver({ state: 'live' }), []))
  expect(chip()?.dataset.tone).toBe('ok')
  expect(chip()?.textContent).toContain('events → events.sky.tun.zip')

  // Opening popover shows "No endpoints yet", Settings link, and Turn off button.
  await act(async () => chip()!.click())
  const p = pop()!
  expect(p.querySelector('[data-events-empty]')?.textContent).toContain('No endpoints yet')
  expect(p.textContent).toContain('Settings › Sharing › Events')
  const turnOffBtn = p.querySelector<HTMLButtonElement>('[data-events-turn-off]')!
  expect(turnOffBtn.textContent).toBe('Turn off')

  // Clicking Turn off calls events_receiver_disable with no confirmation and hides the chip.
  await act(async () => turnOffBtn.click())
  expect(disable).toHaveBeenCalledOnce()
  expect(chip()).toBeNull()
})

test('hidden when receiver is off/none; shows quiet green chip when active and blips once on new delivery (respecting motionAllowed)', async () => {
  await mount()
  expect(chip()).toBeNull()

  const rx = makeReceiver()
  const ep = makeEndpoint({ counters: { accepted: 10, rejected: {}, bytes: 100, last_ms: Date.now() - 120_000 } })
  // Even with endpoints present, stopped receiver hides the chip.
  await act(async () => useEventsStatus.getState().replace(makeReceiver({ state: 'stopped' }), [ep]))
  expect(chip()).toBeNull()

  await act(async () => useEventsStatus.getState().replace(rx, [ep]))

  expect(chip()?.dataset.tone).toBe('ok')
  expect(chip()?.textContent).toContain('events → events.sky.tun.zip')
  expect(dot()?.dataset.blip).toBeUndefined() // baseline load does not blip

  // New delivery increments accepted -> triggers one green blip.
  await act(async () =>
    useEventsStatus.getState().replace(rx, [{ ...ep, counters: { ...ep.counters, accepted: 11 } }]),
  )
  expect(dot()?.dataset.blip).toBe('1')
  expect(dot()?.className).toContain('events-dot-blip')

  // Respects motionAllowed() === false.
  await act(async () => useAnimations.setState({ enabled: false }))
  expect(dot()?.dataset.blip).toBeUndefined()
  expect(dot()?.className).not.toContain('events-dot-blip')
})

test('turns amber with pending count and popover lists endpoints, Review button, and Settings link', async () => {
  const rx = makeReceiver()
  const gh = makeEndpoint({
    name: 'github',
    id: 'k7Qx2mPa9rTe4vWb',
    counters: { accepted: 212, rejected: { unauthorized: 3 }, bytes: 2048, last_ms: Date.now() - 120_000 },
  })
  const linear = makeEndpoint({
    name: 'linear',
    id: 'Ln9Kp2Qr4St6Vw8X',
    approval: 'pending',
    counters: { accepted: 0, rejected: {}, bytes: 0, last_ms: null },
  })
  useEventsStatus.getState().replace(rx, [gh, linear])
  await mount()

  expect(chip()?.dataset.tone).toBe('amber')
  expect(chip()?.textContent).toContain('events → events.sky.tun.zip · 1 to approve')

  await act(async () => chip()!.click())
  const p = pop()!
  expect(p.textContent).toContain('Events · events.sky.tun.zip')
  expect(p.querySelector('[data-events-row="github"]')?.textContent).toContain('/k7Qx…vWb')
  expect(p.querySelector('[data-events-row="github"]')?.textContent).toContain('212 · last 2m')
  expect(p.querySelector('[data-events-row="linear"]')?.textContent).toContain('awaiting approval')
  expect(p.textContent).toContain('Rejected requests (3)')

  // Clicking Review navigates to Settings › Sharing › Events.
  const reviewBtn = p.querySelector<HTMLButtonElement>('[data-events-row="linear"] button')!
  expect(reviewBtn.textContent).toBe('Review')
  await act(async () => reviewBtn.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'events' } })

  // Reopen and click footer link.
  navigate.mockClear()
  await act(async () => chip()!.click())
  const settingsBtn = [...pop()!.querySelectorAll('button')].find((b) => b.textContent?.includes('Settings › Sharing › Events'))!
  await act(async () => settingsBtn.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'events' } })
})
