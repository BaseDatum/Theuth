import { beforeEach, expect, test } from 'vitest'
import type { EndpointView, ReceiverView } from '@/rpc/bindings/method.webhooks.output'
import {
  eventsChipModel,
  formatLastDelivery,
  isReceiverActive,
  shortenEndpointPath,
  useEventsStatus,
} from './events-status'

const makeReceiver = (over: Partial<ReceiverView> = {}): ReceiverView => ({
  host: 'events.sky.tun.zip',
  url: 'https://events.sky.tun.zip',
  engine: 'studio',
  state: 'live',
  share_id: 'sh_1',
  bytes: 0,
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
  counters: { accepted: 5, rejected: {}, bytes: 128, last_ms: 1_000 },
  ...over,
})

beforeEach(() => {
  useEventsStatus.getState().reset()
})

test('isReceiverActive treats live, pending, and offline as active and stopped/none/null as off', () => {
  expect(isReceiverActive(null)).toBe(false)
  expect(isReceiverActive(undefined)).toBe(false)
  expect(isReceiverActive(makeReceiver({ state: 'none' }))).toBe(false)
  expect(isReceiverActive(makeReceiver({ state: 'stopped' }))).toBe(false)
  expect(isReceiverActive(makeReceiver({ state: 'live' }))).toBe(true)
  expect(isReceiverActive(makeReceiver({ state: 'pending' }))).toBe(true)
  expect(isReceiverActive(makeReceiver({ state: 'offline' }))).toBe(true)
})

test('eventsChipModel shows chip for active receiver with zero endpoints and hides when off/none', () => {
  expect(eventsChipModel(null, [makeEndpoint()])).toBeNull()
  expect(eventsChipModel(makeReceiver({ state: 'none', host: '', url: '' }), [])).toBeNull()
  expect(eventsChipModel(makeReceiver({ state: 'stopped' }), [makeEndpoint()])).toBeNull()

  expect(eventsChipModel(makeReceiver({ state: 'live' }), [])).toEqual({
    host: 'events.sky.tun.zip',
    pendingCount: 0,
    invalidCount: 0,
    rejectedTotal: 0,
    tone: 'ok',
    pendingLabel: null,
    endpoints: [],
  })

  expect(eventsChipModel(makeReceiver({ state: 'pending' }), [])).toMatchObject({
    host: 'events.sky.tun.zip',
    tone: 'ok',
    endpoints: [],
  })

  expect(
    eventsChipModel(makeReceiver({ state: 'live' }), [
      makeEndpoint({ approval: 'changed', counters: { accepted: 0, rejected: { unauthorized: 2 }, bytes: 0, last_ms: null } }),
    ]),
  ).toMatchObject({
    tone: 'amber',
    pendingCount: 1,
    pendingLabel: '1 to approve',
    rejectedTotal: 2,
  })
})

test('store replace tracks delivery blips and setReceiver updates state without bliping', () => {
  const rx = makeReceiver()
  const ep = makeEndpoint()
  useEventsStatus.getState().replace(rx, [ep])
  expect(useEventsStatus.getState().blipSeq).toBe(0)

  useEventsStatus.getState().replace(rx, [{ ...ep, counters: { ...ep.counters, accepted: 6 } }])
  expect(useEventsStatus.getState().blipSeq).toBe(1)

  useEventsStatus.getState().setReceiver(makeReceiver({ state: 'stopped' }))
  expect(useEventsStatus.getState().receiver?.state).toBe('stopped')
  expect(useEventsStatus.getState().blipSeq).toBe(1)

  expect(shortenEndpointPath('k7Qx2mPa9rTe4vWb')).toBe('/k7Qx…vWb')
  expect(formatLastDelivery(1000, 30_000)).toBe('just now')
})
