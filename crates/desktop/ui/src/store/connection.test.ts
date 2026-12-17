import { QueryClient } from '@tanstack/react-query'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { canMountBeforeInfo, connectionLost, createConnection, followConnection, mirror, routerMounted, watchDrops } from './connection'
import type { Api } from '@/rpc/bindings/client'
import type { ConnState, Retry } from '@/rpc/client'
import type { Info } from "@/rpc/bindings/method.rpc_2dcompose.output"

beforeEach(() => {
  vi.useFakeTimers()
  vi.stubGlobal('window', globalThis)
})
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

const setup = () => {
  const conn = createConnection()
  conn.setState({ info: {} as Info, state: 'open' })
  const drops = watchDrops()
  const set = (s: 'open' | 'reconnecting' | 'connecting') => {
    conn.getState().setConnState(s)
    return drops.next(s)
  }
  const mounted = () => routerMounted(conn.getState(), false)
  return { conn, set, mounted }
}

test('a drop reports its gap once the socket is open again', async () => {
  const { set, mounted } = setup()
  set('reconnecting')
  await vi.advanceTimersByTimeAsync(500)
  set('connecting')
  expect(mounted()).toBe(true)
  await vi.advanceTimersByTimeAsync(2_000)
  expect(set('open')).toBe(2_500)
  expect(set('open')).toBeUndefined()
})

test('a booted app keeps its router through a drop of any length; only a refusal gives the screen back', async () => {
  const { conn, set, mounted } = setup()
  set('reconnecting')
  await vi.advanceTimersByTimeAsync(10 * 60_000)
  expect(mounted()).toBe(true)
  expect(routerMounted(conn.getState(), true)).toBe(false)
  set('open')
  expect(mounted()).toBe(true)
  expect(routerMounted(conn.getState(), true)).toBe(true)
})

test('no info yet: the startup screen, whatever the state', () => {
  const conn = createConnection()
  conn.setState({ state: 'open' })
  expect(routerMounted(conn.getState(), false)).toBe(false)
})

test('pop-out allowBeforeInfo mounts once discovery is ready and api is wired, while main stays gated on info', () => {
  const conn = createConnection()
  conn.setState({ state: 'open', api: {} as Api })
  // Not ready while discovery is still pending.
  expect(routerMounted(conn.getState(), false, true)).toBe(false)
  // Discovery ready: pop-out mounts immediately while main window still waits for info().
  conn.setState({ discovery: { phase: 'legacy', capabilities: null, document: null, unavailable: new Set() } })
  expect(routerMounted(conn.getState(), false, false)).toBe(false)
  expect(routerMounted(conn.getState(), false, true)).toBe(true)
  // An error before info arrives falls back to the connect screen.
  conn.setState({ error: 'old daemon' })
  expect(routerMounted(conn.getState(), false, true)).toBe(false)
  // Discovery failure always unmounts.
  conn.setState({ error: undefined, discovery: { phase: 'failed', capabilities: null, document: null, unavailable: new Set(), error: 'boom' } })
  expect(routerMounted(conn.getState(), false, true)).toBe(false)
})

test('open clears the backoff in the store, whatever order the client reports it in', () => {
  const conn = createConnection()
  conn.setState({ state: 'reconnecting', retryAt: Date.now() + 4_000, attempt: 3 })
  conn.getState().setConnState('open')
  expect(conn.getState()).toMatchObject({ state: 'open', retryAt: null, attempt: 0 })
})

/** A client the test drives: `state`/`retry` are what it would answer now, `emit` what it reports. */
const fakeClient = () => {
  const listeners = new Set<(s: ConnState) => void>()
  const c = {
    state: 'closed' as ConnState,
    retry: { at: null, attempt: 0 } as Retry,
    onState(cb: (s: ConnState) => void) {
      listeners.add(cb)
      cb(c.state)
      return () => listeners.delete(cb)
    },
    onRetry: () => () => true,
    emit(s: ConnState) {
      c.state = s
      for (const cb of listeners) cb(s)
    },
  }
  return c
}

test('mirror: a window coming back re-reads the client, so a state it missed does not linger', () => {
  const doc = Object.assign(new EventTarget(), { visibilityState: 'visible' })
  vi.stubGlobal('document', doc)
  vi.stubGlobal('window', Object.assign(new EventTarget(), { setTimeout, clearTimeout }))
  const conn = createConnection()
  const client = fakeClient()
  const ctl = new AbortController()
  const seen: ConnState[] = []
  mirror(conn, client, ctl.signal, (s) => seen.push(s))
  client.emit('reconnecting')
  conn.setState({ retryAt: Date.now() + 2_000, attempt: 1 })
  // Reopened without the store hearing it (the case §4's re-read exists for).
  client.state = 'open'
  doc.dispatchEvent(new Event('visibilitychange'))
  expect(conn.getState()).toMatchObject({ state: 'open', retryAt: null, attempt: 0 })
  expect(seen).toEqual(['closed', 'reconnecting', 'open'])
  // Aborted (a relaunch replaced it): the old client's close no longer reaches the store.
  ctl.abort()
  client.emit('closed')
  doc.dispatchEvent(new Event('visibilitychange'))
  expect(conn.getState().state).toBe('open')
})

test('resume after longer than the old 10 s grace with the engine still down keeps the router mounted', async () => {
  const doc = Object.assign(new EventTarget(), { visibilityState: 'visible' })
  vi.stubGlobal('document', doc)
  vi.stubGlobal('window', Object.assign(new EventTarget(), { setTimeout, clearTimeout }))
  const conn = createConnection()
  conn.setState({ info: {} as Info, state: 'open' })
  const drops = watchDrops()
  // Backgrounded: the socket dies while the page is hidden.
  doc.visibilityState = 'hidden'
  doc.dispatchEvent(new Event('visibilitychange'))
  conn.getState().setConnState('reconnecting')
  drops.next('reconnecting')
  await vi.advanceTimersByTimeAsync(5 * 60_000)
  // Reopened: the engine (an embedded iOS one restarting, a sleeping desktop's) is still down for 20 s.
  doc.visibilityState = 'visible'
  doc.dispatchEvent(new Event('visibilitychange'))
  await vi.advanceTimersByTimeAsync(20_000)
  expect(conn.getState().state).toBe('reconnecting')
  expect(routerMounted(conn.getState(), false)).toBe(true)
  // 10 more minutes (an embedded engine that has to restart): still the last state, never the startup screen.
  await vi.advanceTimersByTimeAsync(10 * 60_000)
  expect(routerMounted(conn.getState(), false)).toBe(true)
  conn.getState().setConnState('open')
  expect(drops.next('open')).toBe(15 * 60_000 + 20_000)
  expect(routerMounted(conn.getState(), false)).toBe(true)
})

test('a cold start with no state, a refusal and a failed discovery still get the startup screen', () => {
  const cold = createConnection()
  for (const state of ['connecting', 'reconnecting', 'open'] as const) {
    cold.setState({ state })
    expect(routerMounted(cold.getState(), false)).toBe(false)
  }
  const refused = createConnection()
  refused.setState({ info: {} as Info, state: 'reconnecting' })
  expect(routerMounted(refused.getState(), true)).toBe(false)
  const failed = createConnection()
  failed.setState({ info: {} as Info, state: 'open', discovery: { phase: 'failed', capabilities: null, document: null, unavailable: new Set(), error: 'boom' } })
  expect(routerMounted(failed.getState(), false)).toBe(false)
})

test('already-paired app on cold launch mounts the router immediately while connecting or reconnecting; refused and unpaired still show StartupScreen', () => {
  const mesh = { id: 'mesh-1', pairedAt: 1_700_000_000_000 }
  const unpaired = { id: 'node-2', pairedAt: 0 }

  // Paired remote/mesh engine always mounts before info on any platform.
  expect(canMountBeforeInfo('mesh-1', [mesh], false, false)).toBe(true)
  expect(canMountBeforeInfo('mesh-1', [mesh], false, true)).toBe(true)
  // Unpaired / offline-introduced node does not mount before info.
  expect(canMountBeforeInfo('node-2', [mesh, unpaired], false, true)).toBe(false)
  // First-ever launch on local (no paired engines, no saved route) keeps StartupScreen.
  expect(canMountBeforeInfo('local', [], false, true)).toBe(false)
  expect(canMountBeforeInfo('local', [], false, false)).toBe(false)
  // Previously-used or paired iOS app on local mounts before info; desktop local keeps LocalStartup.
  expect(canMountBeforeInfo('local', [], true, true)).toBe(true)
  expect(canMountBeforeInfo('local', [mesh], false, true)).toBe(true)
  expect(canMountBeforeInfo('local', [mesh], true, false)).toBe(false)

  // Cold launch while connecting or reconnecting (even after a transient connect error): router mounts, NO StartupScreen.
  const coldPaired = createConnection()
  expect(routerMounted(coldPaired.getState(), false, false, true)).toBe(true)
  coldPaired.setState({ state: 'reconnecting', error: 'link: socket closed' })
  expect(routerMounted(coldPaired.getState(), false, false, true)).toBe(true)

  // Refused engine still shows StartupScreen until open again.
  expect(routerMounted(coldPaired.getState(), true, false, true)).toBe(false)
  coldPaired.setState({ state: 'open' })
  expect(routerMounted(coldPaired.getState(), true, false, true)).toBe(true)

  // Discovery failure still shows StartupScreen even when paired.
  coldPaired.setState({ discovery: { phase: 'failed', capabilities: null, document: null, unavailable: new Set(), error: 'bad schema' } })
  expect(routerMounted(coldPaired.getState(), false, false, true)).toBe(false)
})

test('connectionLost: true while connecting or reconnecting (including cold launch), false when open or closed', () => {
  const conn = createConnection()
  expect(connectionLost(conn.getState())).toBe(true)
  for (const [state, lost] of [['open', false], ['reconnecting', true], ['connecting', true], ['closed', false]] as const) {
    conn.setState({ state })
    expect(connectionLost(conn.getState())).toBe(lost)
  }
  conn.setState({ info: {} as Info })
  for (const [state, lost] of [['open', false], ['reconnecting', true], ['connecting', true], ['closed', false]] as const) {
    conn.setState({ state })
    expect(connectionLost(conn.getState())).toBe(lost)
  }
})

test('reads follow the socket on cold launch: queries pause while connecting and run as soon as open', async () => {
  const conn = createConnection()
  const off = followConnection(conn)
  const qc = new QueryClient()
  qc.mount()
  const fetchIt = vi.fn(async () => 'loaded')
  const pending = qc.fetchQuery({ queryKey: ['cold'], queryFn: fetchIt, staleTime: 0 })
  await vi.advanceTimersByTimeAsync(5_000)
  expect(fetchIt).not.toHaveBeenCalled()
  expect(qc.getQueryState(['cold'])).toMatchObject({ fetchStatus: 'paused', error: null })

  conn.getState().setConnState('open')
  await expect(pending).resolves.toBe('loaded')
  expect(fetchIt).toHaveBeenCalledTimes(1)
  off()
  qc.unmount()
})

test('reads follow the socket: a drop pauses queries on their cached data (no error), reconnect refetches the stale ones', async () => {
  const conn = createConnection()
  conn.setState({ info: {} as Info, state: 'open' })
  const off = followConnection(conn)
  const qc = new QueryClient()
  qc.mount()
  let n = 0
  const fetchIt = vi.fn(async () => ++n)
  const observe = () => qc.fetchQuery({ queryKey: ['k'], queryFn: fetchIt, staleTime: 0 })
  await expect(observe()).resolves.toBe(1)

  conn.getState().setConnState('reconnecting')
  const during = observe()
  await vi.advanceTimersByTimeAsync(60_000)
  expect(fetchIt).toHaveBeenCalledTimes(1)
  expect(qc.getQueryState(['k'])).toMatchObject({ status: 'success', data: 1, error: null, fetchStatus: 'paused' })

  conn.getState().setConnState('open')
  await expect(during).resolves.toBe(2)
  expect(qc.getQueryState(['k'])).toMatchObject({ status: 'success', data: 2, fetchStatus: 'idle' })
  off()
  qc.unmount()
})
