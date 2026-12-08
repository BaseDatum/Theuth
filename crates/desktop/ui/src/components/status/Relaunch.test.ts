// A dead local daemon is not a dead end: after the old splash's 10 s the status line offers Relaunch (desktop) or
// Reconnect (iOS), on the local engine only, through the same `onRelaunch` the startup screen's buttons call.
import '../settings/test-dom'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL, useEngines } from '@/link/engines'
import { useEventRate } from '@/store/event-rate'
import { scope } from '@/store/engine-scope'
import { useNotices } from '@/store/notices'
import { useRelaunch } from '@/store/relaunch'
import type { RpcClient } from '@/rpc/client'
import { PhoneStatusLine } from './PhoneStatusLine'
import { StatusBar } from './StatusBar'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))
const env = vi.hoisted(() => ({ mobile: false, ios: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => env.mobile }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<object>()), isIos: () => env.ios }))

const local = scope(LOCAL)
const run = vi.fn()

beforeEach(() => {
  vi.useFakeTimers()
  useNotices.getState().clear()
  useEventRate.getState().reset()
  useEngines.setState({ active: LOCAL })
  useRelaunch.setState({ run })
  local.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: { name: 'Studio' } as never, client: { retryNow: vi.fn() } as unknown as RpcClient })
  run.mockClear()
  env.mobile = false
  env.ios = false
})
afterEach(() => {
  document.body.innerHTML = ''
  vi.useRealTimers()
  useRelaunch.setState({ run: null })
  useEngines.setState({ active: LOCAL })
})

const mount = async (el: ReactElement) => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(el))
  return host
}
const wait = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)))
const drop = (conn = local.connection) => act(async () => conn.setState({ state: 'reconnecting', retryAt: Date.now() + 5_000, attempt: 1 }))
const relaunch = (host: ParentNode) => host.querySelector<HTMLButtonElement>('[data-relaunch]')

test('desktop: local engine down for 10 s shows Relaunch beside Retry now; pressing it relaunches', async () => {
  const host = await mount(h(StatusBar))
  await drop()
  await wait(9_000)
  expect(relaunch(host)).toBeNull()
  expect(host.textContent).toContain('Retry now')
  await wait(1_100)
  expect(relaunch(host)!.textContent).toBe('Relaunch')
  expect(host.querySelector('[data-reconnect]')!.textContent).toMatch(/Retry now · Relaunch$/)
  await act(async () => relaunch(host)!.click())
  expect(run).toHaveBeenCalledExactlyOnceWith('relaunch')
})

test('down for under 10 s, open, or back open again: no Relaunch', async () => {
  const host = await mount(h(StatusBar))
  expect(relaunch(host)).toBeNull()
  await drop()
  await wait(9_500)
  expect(relaunch(host)).toBeNull()
  // It came back: the offer goes, and a later outage starts its 10 s over.
  await act(async () => local.connection.setState({ state: 'open', retryAt: null, attempt: 0 }))
  await wait(30_000)
  expect(relaunch(host)).toBeNull()
  await drop()
  await wait(9_500)
  expect(relaunch(host)).toBeNull()
  await wait(1_000)
  expect(relaunch(host)).not.toBeNull()
  await act(async () => local.connection.setState({ state: 'open', retryAt: null, attempt: 0 }))
  expect(relaunch(host)).toBeNull()
})

test('time the page is hidden does not count toward the 10 s', async () => {
  const host = await mount(h(StatusBar))
  await drop()
  await wait(6_000)
  const hide = (state: 'hidden' | 'visible') => act(async () => {
    Object.defineProperty(document, 'visibilityState', { value: state, configurable: true })
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await hide('hidden')
  await wait(60_000)
  await hide('visible')
  expect(relaunch(host)).toBeNull()
  await wait(9_000)
  expect(relaunch(host)).toBeNull()
  await wait(1_100)
  expect(relaunch(host)).not.toBeNull()
  Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true })
})

test('a link engine never offers it, however long it is down', async () => {
  useEngines.setState({ active: 'link-1' })
  const link = scope('link-1')
  link.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: { name: 'Node' } as never, client: { retryNow: vi.fn() } as unknown as RpcClient })
  const host = await mount(h(StatusBar))
  await drop(link.connection)
  await wait(120_000)
  expect(host.querySelector('[data-reconnect]')).not.toBeNull()
  expect(relaunch(host)).toBeNull()
})

test('phone: the status line offers Relaunch after 10 s and not before; pressing it relaunches', async () => {
  env.mobile = true
  const host = await mount(h(PhoneStatusLine))
  await drop()
  await wait(9_000)
  expect(relaunch(host)).toBeNull()
  await wait(1_100)
  expect(relaunch(host)!.textContent).toBe('Relaunch')
  await act(async () => relaunch(host)!.click())
  expect(run).toHaveBeenCalledExactlyOnceWith('relaunch')
})

test('iOS: the same offer reads Reconnect and re-joins the embedded engine (the splash Retry meant join)', async () => {
  env.mobile = true
  env.ios = true
  const host = await mount(h(PhoneStatusLine))
  await drop()
  await wait(10_100)
  expect(relaunch(host)!.textContent).toBe('Reconnect')
  await act(async () => relaunch(host)!.click())
  expect(run).toHaveBeenCalledExactlyOnceWith('join')
})

test('phone: a link engine never offers it', async () => {
  env.mobile = true
  useEngines.setState({ active: 'link-1' })
  const link = scope('link-1')
  link.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: { name: 'Node' } as never, client: { retryNow: vi.fn() } as unknown as RpcClient })
  const host = await mount(h(PhoneStatusLine))
  await drop(link.connection)
  await wait(120_000)
  expect(host.textContent).toContain('offline')
  expect(relaunch(host)).toBeNull()
})
