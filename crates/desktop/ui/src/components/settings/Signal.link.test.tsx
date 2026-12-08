import './test-dom'
import { act } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { SignalEvent, SignalStatus } from '@/rpc/bindings/method.signal.output'
import { button, flush, mount, setVisibility, type Mounted } from './link-test-kit'

const hoisted = vi.hoisted(() => ({
  status: null as unknown as SignalStatus,
  api: {
    signal_status: vi.fn<() => Promise<SignalStatus>>(),
    signal_link: vi.fn<() => Promise<string>>(),
    signal_link_watch: vi.fn<(watching: boolean) => Promise<null>>(),
    signal_unlink: vi.fn<() => Promise<null>>(),
    signal_allow: vi.fn<(n: string) => Promise<null>>(),
    signal_remove_allowed: vi.fn<(n: string) => Promise<null>>(),
  },
}))
const { api } = hoisted

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => hoisted.api,
}))
vi.mock('@/components/settings/Channels', async (original) => ({
  ...(await original<typeof import('./Channels')>()),
  useChannelEvents: () => undefined,
}))

const { Signal } = await import('./Signal')
const { queryKeys } = await import('@/lib/rpc')

const urlA = 'sgnl://linkdevice?uuid=uuid-A&pub_key=key-A'
const urlB = 'sgnl://linkdevice?uuid=uuid-B&pub_key=key-B'
const status = (state: SignalEvent | null, registered = false): SignalStatus => ({
  state,
  registered,
  number: registered ? '+15551234567' : null,
  owner: '',
  allowed: [],
  threads: [],
})
const qr = (url: string): SignalEvent => ({ type: 'LinkUrl', url, expires_at_ms: Date.now() + 60_000 })
const watchCalls = () => api.signal_link_watch.mock.calls.map((c) => c[0])
const hasQr = (m: Mounted) => m.host.textContent!.includes('Link this device') || m.host.querySelector('svg:not([class])') !== null

/** The engine changes state and a bus event refetches the status. */
async function engine(m: Mounted, next: SignalEvent | null, registered = false) {
  hoisted.status = status(next, registered)
  await act(async () => void m.qc.invalidateQueries({ queryKey: queryKeys.signal }))
  await flush()
}

let m: Mounted
const INTERVAL = 20_000
const tick = (ms: number) => act(async () => void vi.advanceTimersByTime(ms))

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' })
  hoisted.status = status({ type: 'NotLinked' })
  for (const fn of Object.values(api)) fn.mockReset()
  api.signal_status.mockImplementation(async () => hoisted.status)
  api.signal_link.mockResolvedValue(urlA)
  api.signal_link_watch.mockResolvedValue(null)
})
afterEach(async () => {
  await m?.unmount()
  vi.useRealTimers()
})

describe('Signal link panel', () => {
  it('opening the page in NotLinked shows the prompt, no QR, and calls neither link nor link_watch', async () => {
    m = await mount(Signal)
    expect(m.host.textContent).toContain('Not linked — press Link')
    expect(hasQr(m)).toBe(false)
    expect(button(m.host, 'Link')).toBeTruthy()
    await tick(3 * INTERVAL)
    expect(api.signal_link).not.toHaveBeenCalled()
    expect(api.signal_link_watch).not.toHaveBeenCalled()
    await m.unmount()
    expect(api.signal_link_watch).not.toHaveBeenCalled()
  })

  it.each([
    ['Linked', { type: 'Linked', number: '+15551234567' } as SignalEvent],
    ['Connected', { type: 'Connected' } as SignalEvent],
    ['Disconnected', { type: 'Disconnected', retry_in_secs: 5 } as SignalEvent],
  ])('%s sends no watch at all, not even on unmount', async (_name, state) => {
    hoisted.status = status(state, true)
    m = await mount(Signal)
    expect(button(m.host, 'Unlink')).toBeTruthy()
    await tick(3 * INTERVAL)
    await m.unmount()
    expect(api.signal_link_watch).not.toHaveBeenCalled()
  })

  it('a QR on screen holds the lease: watch(true) at once, every 20 s, watch(false) on unmount', async () => {
    hoisted.status = status(qr(urlA))
    m = await mount(Signal)
    expect(watchCalls()).toEqual([true])
    await tick(INTERVAL)
    expect(watchCalls()).toEqual([true, true])
    await tick(INTERVAL)
    expect(watchCalls()).toEqual([true, true, true])
    await m.unmount()
    expect(watchCalls()).toEqual([true, true, true, false])
    await tick(3 * INTERVAL)
    expect(watchCalls()).toEqual([true, true, true, false])
    expect(vi.getTimerCount()).toBe(0)
    expect(api.signal_link).not.toHaveBeenCalled()
  })

  it('a pending Link holds the lease before the first QR exists', async () => {
    api.signal_link.mockReturnValue(new Promise(() => undefined))
    m = await mount(Signal)
    expect(watchCalls()).toEqual([])
    await act(async () => button(m.host, 'Link')!.click())
    await flush()
    expect(api.signal_link).toHaveBeenCalledTimes(1)
    expect(watchCalls()).toEqual([true])
    await tick(INTERVAL)
    expect(watchCalls()).toEqual([true, true])
  })

  it('does not release between link() resolving and the status refetch that shows the QR', async () => {
    let finish!: (v: string) => void
    api.signal_link.mockReturnValue(new Promise<string>((r) => (finish = r)))
    m = await mount(Signal)
    await act(async () => button(m.host, 'Link')!.click())
    await flush()
    let release!: (s: SignalStatus) => void
    api.signal_status.mockImplementation(() => new Promise<SignalStatus>((r) => (release = r)))
    await act(async () => finish(urlA))
    await flush()
    expect(watchCalls()).toEqual([true])
    await act(async () => release(status(qr(urlA))))
    await flush()
    expect(watchCalls()).toEqual([true])
    expect(hasQr(m)).toBe(true)
  })

  it('the QR follows the live status: A then B shows B only', async () => {
    hoisted.status = status(qr(urlA))
    m = await mount(Signal)
    expect(m.host.textContent).toContain(urlA)
    await engine(m, qr(urlB))
    expect(m.host.textContent).toContain(urlB)
    expect(m.host.textContent).not.toContain(urlA)
    expect(watchCalls()).toEqual([true])
  })

  it('a Link result never pins a QR: after Link→A the live B replaces it, and leaving LinkUrl drops it', async () => {
    m = await mount(Signal)
    await engine(m, qr(urlA))
    await act(async () => button(m.host, 'Link')!.click())
    await flush()
    expect(m.host.textContent).toContain(urlA)
    await engine(m, qr(urlB))
    expect(m.host.textContent).toContain(urlB)
    expect(m.host.textContent).not.toContain(urlA)
    await engine(m, { type: 'LinkExpired' })
    expect(hasQr(m)).toBe(false)
    expect(m.host.textContent).not.toContain(urlA)
    expect(m.host.textContent).not.toContain(urlB)
    expect(button(m.host, 'Link')!.disabled).toBe(false)
  })

  it('a link() result the status never reported shows no QR', async () => {
    api.signal_link.mockResolvedValue('sgnl://linkdevice?uuid=STALE&pub_key=x')
    m = await mount(Signal)
    await act(async () => button(m.host, 'Link')!.click())
    await flush()
    expect(m.host.textContent).not.toContain('STALE')
    expect(hasQr(m)).toBe(false)
  })

  it.each<[string, SignalEvent, string]>([
    ['NotLinked', { type: 'NotLinked' }, 'Not linked — press Link'],
    ['LinkExpired', { type: 'LinkExpired' }, 'Code expired — press Link for a new one'],
  ])('%s: label, Link available, no Unlink, no QR, even when registered is stale-true', async (_n, state, label) => {
    for (const registered of [false, true]) {
      hoisted.status = status(state, registered)
      m = await mount(Signal)
      expect(m.host.textContent).toContain(label)
      expect(button(m.host, 'Link')).toBeTruthy()
      expect(button(m.host, 'Unlink')).toBeUndefined()
      expect(hasQr(m)).toBe(false)
      await m.unmount()
    }
    expect(api.signal_link).not.toHaveBeenCalled()
    expect(api.signal_link_watch).not.toHaveBeenCalled()
  })

  it('LinkExpired after a QR: lease released once, interval stopped, QR gone', async () => {
    hoisted.status = status(qr(urlA))
    m = await mount(Signal)
    await engine(m, { type: 'LinkExpired' })
    expect(watchCalls()).toEqual([true, false])
    expect(vi.getTimerCount()).toBe(0)
    expect(hasQr(m)).toBe(false)
    await m.unmount()
    expect(watchCalls()).toEqual([true, false])
  })

  it('becoming linked releases the lease', async () => {
    hoisted.status = status(qr(urlA))
    m = await mount(Signal)
    await engine(m, { type: 'Linked', number: '+15551234567' }, true)
    expect(watchCalls()).toEqual([true, false])
    expect(button(m.host, 'Unlink')).toBeTruthy()
  })

  it('Linked wins over a Link call still pending: the lease is released and stays released', async () => {
    api.signal_link.mockReturnValue(new Promise(() => undefined))
    m = await mount(Signal)
    await act(async () => button(m.host, 'Link')!.click())
    await flush()
    expect(watchCalls()).toEqual([true])
    await engine(m, { type: 'Connected' }, true)
    expect(watchCalls()).toEqual([true, false])
    await tick(3 * INTERVAL)
    expect(watchCalls()).toEqual([true, false])
  })

  it('a hidden page releases the lease and a visible one renews it, while the QR stays', async () => {
    hoisted.status = status(qr(urlA))
    m = await mount(Signal)
    await setVisibility('hidden')
    expect(watchCalls()).toEqual([true, false])
    await tick(2 * INTERVAL)
    expect(watchCalls()).toEqual([true, false])
    await setVisibility('visible')
    expect(watchCalls()).toEqual([true, false, true])
    expect(hasQr(m)).toBe(true)
  })

  it('a failing watch call never breaks the panel', async () => {
    api.signal_link_watch.mockRejectedValue(new Error('engine away'))
    hoisted.status = status(qr(urlA))
    m = await mount(Signal)
    await tick(INTERVAL)
    await flush()
    expect(m.host.textContent).toContain(urlA)
  })
})
