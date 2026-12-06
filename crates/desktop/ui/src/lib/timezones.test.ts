import '@/components/settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { MAX_ZONES, deviceZone, getZones, setZones, subscribeZones, syncZones, usePreferredZones } from './timezones'

const KEY = 'theuth.timezones'
const cached = () => JSON.parse(localStorage.getItem(KEY)!) as string[]
type Rpc = { timezones_get: ReturnType<typeof vi.fn>; timezones_set: ReturnType<typeof vi.fn> }
/** A mocked engine holding `stored`; `timezones_set` answers the cleaned list the real engine would (valid, deduped). */
function engine(stored: string[]): Rpc & Api {
  const rpc: Rpc = {
    timezones_get: vi.fn(async () => ({ zones: stored })),
    timezones_set: vi.fn(async (zones: string[]) => {
      stored = [...new Set(zones.filter((z) => z !== 'Mars/Olympus'))].slice(0, 6)
      if (!stored.length) stored = ['UTC']
      return { zones: stored }
    }),
  }
  return rpc as unknown as Rpc & Api
}
beforeEach(() => localStorage.clear())
afterEach(() => vi.restoreAllMocks())

test('default is UTC', () => {
  expect(getZones()).toEqual(['UTC'])
})

test('set / get round-trips through localStorage', () => {
  setZones(['Europe/Paris', 'America/Chicago'])
  expect(getZones()).toEqual(['Europe/Paris', 'America/Chicago'])
  expect(JSON.parse(localStorage.getItem(KEY)!)).toEqual(['Europe/Paris', 'America/Chicago'])
})

test('the snapshot is referentially stable until the stored value changes', () => {
  setZones(['Asia/Tokyo'])
  expect(getZones()).toBe(getZones())
})

test('invalid and duplicate stored entries are dropped; an emptied list stays empty', () => {
  localStorage.setItem(KEY, JSON.stringify(['Europe/Paris', 'Mars/Olympus', 42, 'Europe/Paris', 'UTC']))
  expect(getZones()).toEqual(['Europe/Paris', 'UTC'])
  localStorage.setItem(KEY, '[]')
  expect(getZones()).toEqual([])
  localStorage.setItem(KEY, '{not json')
  expect(getZones()).toEqual(['UTC'])
})

test('setZones validates, dedupes and caps at six', () => {
  setZones(['UTC', 'Nope/Zone', 'UTC', 'Europe/Paris', 'America/Chicago', 'Asia/Tokyo', 'Asia/Kolkata', 'Australia/Sydney', 'Europe/London'])
  expect(MAX_ZONES).toBe(6)
  expect(getZones()).toEqual(['UTC', 'Europe/Paris', 'America/Chicago', 'Asia/Tokyo', 'Asia/Kolkata', 'Australia/Sydney'])
})

test('subscribers hear same-window changes and another tab’s storage event', () => {
  const heard = vi.fn()
  const off = subscribeZones(heard)
  setZones(['Asia/Tokyo'])
  expect(heard).toHaveBeenCalledTimes(1)
  localStorage.setItem(KEY, JSON.stringify(['Europe/Paris']))
  window.dispatchEvent(new window.StorageEvent('storage', { key: KEY }))
  expect(heard).toHaveBeenCalledTimes(2)
  expect(getZones()).toEqual(['Europe/Paris'])
  window.dispatchEvent(new window.StorageEvent('storage', { key: 'other' }))
  expect(heard).toHaveBeenCalledTimes(2)
  off()
  setZones(['UTC'])
  expect(heard).toHaveBeenCalledTimes(2)
})

test('the device zone comes from Intl and is never part of the stored list', () => {
  expect(deviceZone()).toBe(Intl.DateTimeFormat().resolvedOptions().timeZone)
  setZones(['UTC'])
  expect(JSON.parse(localStorage.getItem(KEY)!)).not.toContain('Local')
})

test('get adopts the engine list over the cache, writes it back and notifies subscribers', async () => {
  localStorage.setItem(KEY, JSON.stringify(['Asia/Tokyo']))
  const api = engine(['Europe/Paris', 'America/Chicago'])
  const heard = vi.fn()
  const off = subscribeZones(heard)
  await syncZones(api)
  off()
  expect(getZones()).toEqual(['Europe/Paris', 'America/Chicago'])
  expect(cached()).toEqual(['Europe/Paris', 'America/Chicago'])
  expect(heard).toHaveBeenCalledTimes(1)
  expect(api.timezones_set).not.toHaveBeenCalled()
})

test('an engine list equal to the cache does not notify', async () => {
  setZones(['Asia/Tokyo'])
  const heard = vi.fn()
  const off = subscribeZones(heard)
  await syncZones(engine(['Asia/Tokyo']))
  off()
  expect(heard).not.toHaveBeenCalled()
})

test('migration: a default engine and a non-default local list push the local list once and adopt the cleaned answer', async () => {
  localStorage.setItem(KEY, JSON.stringify(['Europe/Paris', 'Asia/Tokyo']))
  const api = engine(['UTC'])
  await syncZones(api)
  expect(api.timezones_set).toHaveBeenCalledTimes(1)
  expect(api.timezones_set).toHaveBeenCalledWith(['Europe/Paris', 'Asia/Tokyo'])
  expect(getZones()).toEqual(['Europe/Paris', 'Asia/Tokyo'])
  await syncZones(api)
  expect(api.timezones_set).toHaveBeenCalledTimes(1)
})

test('no push when the engine already holds a non-default list, or when local is the default or empty', async () => {
  localStorage.setItem(KEY, JSON.stringify(['Asia/Tokyo']))
  const held = engine(['Europe/Paris'])
  await syncZones(held)
  expect(held.timezones_set).not.toHaveBeenCalled()
  expect(getZones()).toEqual(['Europe/Paris'])

  for (const local of [null, '["UTC"]', '[]']) {
    local === null ? localStorage.removeItem(KEY) : localStorage.setItem(KEY, local)
    const fresh = engine(['UTC'])
    await syncZones(fresh)
    expect(fresh.timezones_set).not.toHaveBeenCalled()
    expect(getZones()).toEqual(['UTC'])
  }
})

test('set updates the cache at once, calls timezones_set and adopts the cleaned list', async () => {
  const api = engine(['UTC'])
  const done = setZones(['Europe/Paris', 'Mars/Olympus'], api)
  expect(getZones()).toEqual(['Europe/Paris'])
  await done
  expect(api.timezones_set).toHaveBeenCalledWith(['Europe/Paris'])
  setZones(['Europe/Paris', 'Asia/Tokyo'], null)
  const eng = engine(['UTC'])
  eng.timezones_set.mockResolvedValueOnce({ zones: ['Asia/Tokyo'] })
  await setZones(['Asia/Tokyo', 'UTC'], eng)
  expect(getZones()).toEqual(['Asia/Tokyo'])
  expect(cached()).toEqual(['Asia/Tokyo'])
})

test('RPC failure keeps the cache and does not throw', async () => {
  const api = engine(['Europe/Paris'])
  api.timezones_set.mockRejectedValue(new Error('offline'))
  api.timezones_get.mockRejectedValue(new Error('offline'))
  await expect(setZones(['Asia/Tokyo'], api)).resolves.toBeUndefined()
  expect(getZones()).toEqual(['Asia/Tokyo'])
  await expect(syncZones(api)).resolves.toBeUndefined()
  expect(getZones()).toEqual(['Asia/Tokyo'])
})

test('a fetch that was in flight during a local edit does not overwrite the edit', async () => {
  const api = engine(['Europe/Paris'])
  let release!: () => void
  api.timezones_get.mockImplementationOnce(() => new Promise((r) => (release = () => r({ zones: ['Europe/Paris'] }))))
  const pending = syncZones(api)
  setZones(['Asia/Tokyo'])
  release()
  await pending
  expect(getZones()).toEqual(['Asia/Tokyo'])
})

test('concurrent syncs share one fetch', async () => {
  const api = engine(['Europe/Paris'])
  await Promise.all([syncZones(api), syncZones(api)])
  expect(api.timezones_get).toHaveBeenCalledTimes(1)
})

// The hook: capability gate, mount fetch, window-focus refetch.
let unmount = () => {}
const seen: string[][] = []
let save: ReturnType<typeof usePreferredZones>['setZones']
function Probe() {
  const r = usePreferredZones()
  seen.push(r.zones)
  save = r.setZones
  return null
}
async function mount() {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(Probe)))
  unmount = () => {
    act(() => root.unmount())
    host.remove()
  }
}
/** A ready engine whose discovery document lists exactly `methods`. */
const connect = (api: Api, methods: string[] = ['timezones_get', 'timezones_set']) =>
  useConnection.setState({
    api,
    discovery: {
      ...disconnected(),
      phase: 'ready',
      document: { methods: methods.map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never,
    },
  })
afterEach(() => {
  unmount()
  unmount = () => {}
  seen.length = 0
  useConnection.setState({ api: null, discovery: disconnected() })
})

test('the hook fetches on mount and again on window focus, picking up another device’s change', async () => {
  const api = engine(['Europe/Paris'])
  connect(api)
  await mount()
  expect(seen.at(-1)).toEqual(['Europe/Paris'])
  expect(api.timezones_get).toHaveBeenCalledTimes(1)
  api.timezones_get.mockResolvedValue({ zones: ['Asia/Tokyo'] })
  await act(async () => void window.dispatchEvent(new window.Event('focus')))
  expect(seen.at(-1)).toEqual(['Asia/Tokyo'])
  expect(api.timezones_get).toHaveBeenCalledTimes(2)
})

test('the hook’s setZones saves through the engine', async () => {
  const api = engine(['UTC'])
  connect(api)
  await mount()
  await act(async () => void (await save(['Asia/Tokyo'])))
  expect(api.timezones_set).toHaveBeenCalledWith(['Asia/Tokyo'])
  expect(seen.at(-1)).toEqual(['Asia/Tokyo'])
})

test('an engine without the method stays localStorage-only', async () => {
  const api = engine(['Europe/Paris'])
  connect(api, ['timezones_set'])
  localStorage.setItem(KEY, JSON.stringify(['Asia/Tokyo']))
  await mount()
  await act(async () => void window.dispatchEvent(new window.Event('focus')))
  await act(async () => void (await save(['America/Chicago'])))
  expect(api.timezones_get).not.toHaveBeenCalled()
  expect(api.timezones_set).not.toHaveBeenCalled()
  expect(seen.at(-1)).toEqual(['America/Chicago'])
  expect(cached()).toEqual(['America/Chicago'])
})

test('the snapshot stays referentially stable when the engine returns an unchanged list', async () => {
  setZones(['Europe/Paris'])
  const before = getZones()
  await syncZones(engine(['Europe/Paris']))
  expect(getZones()).toBe(before)
})
