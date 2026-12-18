import { IDBFactory } from 'fake-indexeddb'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { RpcClient } from './client'
import { sharedDiscoveryCache } from './discovery-cache'
import type { ConnState, DropReason, Transport } from './transport'

/** A transport the test drives by hand. */
class Fake implements Transport {
  sent: string[] = []
  resets = 0
  connects = 0
  message: (t: string) => void = () => {}
  state: (s: ConnState, why?: DropReason) => void = () => {}
  constructor(readonly loopback = false) {}
  connect(): Promise<void> {
    this.connects++
    return Promise.resolve()
  }
  send(t: string): void {
    this.sent.push(t)
    const request = JSON.parse(t) as Request
    if (request.method === 'rpc.capabilities') reply(this, { id: request.id, error: { code: -32601, message: 'legacy fixture' } })
  }
  onMessage(cb: (t: string) => void): void {
    this.message = cb
  }
  onState(cb: (s: ConnState, why?: DropReason) => void): void {
    this.state = cb
  }
  reset(): void {
    this.resets++
    this.state('reconnecting')
  }
  close(): void {}
}

// Node has no document; the client listens on it when present.
const doc = Object.assign(new EventTarget(), { visibilityState: 'visible' })
const foreground = () => doc.dispatchEvent(new Event('visibilitychange'))
type Request = { id: number; method: string; params: unknown[] }
const requests = (t: Fake): Request[] => t.sent.map((s) => JSON.parse(s) as Request).filter(r => r.method !== 'rpc.capabilities')
const reply = (t: Fake, frame: object) => t.message(JSON.stringify({ jsonrpc: '2.0', ...frame }))

beforeEach(() => {
  vi.useFakeTimers()
  vi.stubGlobal('document', doc)
  vi.stubGlobal('window', new EventTarget())
  sharedDiscoveryCache.reset()
})
afterEach(() => {
  sharedDiscoveryCache.reset()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

test('foreground probes an open relay socket with ping and resets it when nothing arrives for 5 s', async () => {
  const t = new Fake()
  new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  foreground()
  expect(requests(t).map((r) => r.method)).toEqual(['ping'])
  await vi.advanceTimersByTimeAsync(4_999)
  expect(t.resets).toBe(0)
  await vi.advanceTimersByTimeAsync(1)
  expect(t.resets).toBe(1)
})

test('an error reply to the ping (an engine without it) proves the socket', async () => {
  const t = new Fake()
  new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  foreground()
  reply(t, { id: requests(t)[0]?.id, error: { code: -32601, message: 'no such method' } })
  await vi.advanceTimersByTimeAsync(5_000)
  expect(t.resets).toBe(0)
})

test('a notification while the ping waits behind a slow engine proves the socket', async () => {
  const t = new Fake()
  new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  foreground()
  await vi.advanceTimersByTimeAsync(4_000)
  reply(t, { method: 'subscribe_events', params: { subscription: 7, result: { type: 'TurnStarted' } } })
  await vi.advanceTimersByTimeAsync(10_000)
  expect(t.resets).toBe(0)
})

test('a loopback transport is not probed on foreground on desktop: its sockets do not half-open', async () => {
  const t = new Fake(true)
  new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  foreground()
  expect(requests(t)).toEqual([])
  await vi.advanceTimersByTimeAsync(5_000)
  expect(t.resets).toBe(0)
})

test('on iOS, foreground still probes a loopback transport with a fast 1 s timeout because iOS suspends local sockets in the background', async () => {
  vi.stubGlobal('window', Object.assign(new EventTarget(), { __TAURI_INTERNALS__: {} }))
  vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15', maxTouchPoints: 5 })
  const t = new Fake(true)
  new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  foreground()
  expect(requests(t).map((r) => r.method)).toEqual(['ping'])
  await vi.advanceTimersByTimeAsync(1_000)
  expect(t.resets).toBe(1)
})

test('updateLocalEndpoint skips backoff and redials immediately when the iOS engine rebinds its listener', () => {
  const t = new Fake(true)
  const c = new RpcClient(t)
  t.state('open')
  t.state('reconnecting')
  c.updateLocalEndpoint('ws://127.0.0.1:55555', 'tok')
  expect(t.connects).toBe(1)
})

test('a loopback transport still skips the backoff on foreground while reconnecting', () => {
  const t = new Fake(true)
  new RpcClient(t)
  t.state('open')
  t.state('reconnecting')
  foreground()
  expect(t.connects).toBe(1)
})

test('the reason of a drop is logged once via client_log when the socket is open again', async () => {
  const t = new Fake(true)
  const c = new RpcClient(t, 'desktop-main')
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  c.probe('send-timeout')
  await vi.advanceTimersByTimeAsync(5_000)
  expect(t.resets).toBe(1)
  // The redials (500 ms backoff) fail once with the transport's own close; the first reason stands.
  t.state('connecting')
  t.state('reconnecting', 'onclose code=1006 clean=false')
  await vi.advanceTimersByTimeAsync(1_200)
  t.state('open')
  await vi.advanceTimersByTimeAsync(0)
  const logs = requests(t).filter((r) => r.method === 'client_log')
  expect(logs.map((r) => r.params)).toEqual([['warn', 'desktop-main', 'reconnected after 1200 ms: send-timeout']])
  t.state('reconnecting', 'onclose code=1001 clean=true')
  t.state('open')
  await vi.advanceTimersByTimeAsync(0)
  expect(requests(t).filter((r) => r.method === 'client_log').at(-1)?.params).toEqual([
    'warn',
    'desktop-main',
    'reconnected after 0 ms: onclose code=1001 clean=true',
  ])
  expect(requests(t).filter((r) => r.method === 'client_log')).toHaveLength(2)
})

test('a client without a source logs nothing, and a first dial that fails is not a drop', () => {
  const t = new Fake()
  const quiet = new RpcClient(t)
  t.state('open')
  t.state('reconnecting', 'onclose code=1006 clean=false')
  t.state('open')
  expect(requests(t).filter((r) => r.method === 'client_log')).toEqual([])
  quiet.close()
  const u = new Fake()
  new RpcClient(u, 'island')
  u.state('connecting')
  u.state('reconnecting', 'onclose code=1006 clean=false')
  u.state('open')
  expect(requests(u)).toEqual([])
})

test('foreground while reconnecting skips the backoff', () => {
  const t = new Fake()
  new RpcClient(t)
  t.state('open')
  t.state('reconnecting')
  expect(t.connects).toBe(0)
  foreground()
  expect(t.connects).toBe(1)
  expect(t.resets).toBe(1)
})

test('foreground while connecting resets and redials at once', () => {
  const t = new Fake()
  new RpcClient(t)
  t.state('connecting')
  foreground()
  expect(t.resets).toBe(1)
  expect(t.connects).toBe(1)
})

test('the backoff deadline is observable, and retryNow dials at once and clears it', () => {
  vi.setSystemTime(1_000_000)
  const t = new Fake()
  const c = new RpcClient(t)
  const seen: { at: number | null; attempt: number }[] = []
  c.onRetry((r) => seen.push(r))
  t.state('open')
  t.state('reconnecting')
  expect(seen.at(-1)).toEqual({ at: expect.any(Number), attempt: 1 })
  expect(seen.at(-1)!.at).toBeGreaterThan(Date.now())
  c.retryNow()
  expect(t.connects).toBe(1)
  expect(seen.at(-1)).toEqual({ at: null, attempt: 1 })
  t.state('open')
  expect(seen.at(-1)).toEqual({ at: null, attempt: 0 })
  c.retryNow()
  expect(t.connects).toBe(1)
})

test('a transport that reopens on its own cancels the pending redial: the next drop counts down from scratch', async () => {
  vi.setSystemTime(1_000_000)
  const t = new Fake()
  const c = new RpcClient(t)
  t.state('open')
  t.state('reconnecting')
  // A parked link socket: the engine came back before the 500 ms redial fired.
  t.state('open')
  expect(c.retry).toEqual({ at: null, attempt: 0 })
  await vi.advanceTimersByTimeAsync(100)
  t.state('reconnecting')
  expect(c.retry).toEqual({ at: Date.now() + 500, attempt: 1 })
  // The old outage's timer is gone: nothing dials at its (earlier) deadline.
  await vi.advanceTimersByTimeAsync(400)
  expect(t.connects).toBe(0)
  await vi.advanceTimersByTimeAsync(100)
  expect(t.connects).toBe(1)
})

test('state and lastRx read the live client: every inbound frame stamps lastRx', async () => {
  vi.setSystemTime(1_000_000)
  const t = new Fake()
  const c = new RpcClient(t)
  expect(c.state).toBe('closed')
  expect(c.lastRx).toBe(Number.NEGATIVE_INFINITY)
  t.state('open')
  expect(c.state).toBe('open')
  await vi.advanceTimersByTimeAsync(1_000)
  reply(t, { method: 'unknown', params: { subscription: 'x', result: null } })
  expect(c.lastRx).toBe(Date.now())
})

test('a send in flight when the socket drops is rejected at once, not left hanging', async () => {
  const t = new Fake()
  const c = new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  const send = c.call('send_input', ['s1', 'long message', [], null, 'id-1'])
  t.state('reconnecting')
  await expect(send).rejects.toMatchObject({ code: -32300 })
  // While down, a retry fails fast too.
  await expect(c.call('send_input', ['s1', 'long message', [], null, 'id-1'])).rejects.toMatchObject({ message: 'not connected' })
})

test('probe() on a silent socket resets it, which fails the call parked on it', async () => {
  const t = new Fake()
  const c = new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  const send = expect(c.call('send_input', ['s1', 'hello', [], null, 'id-1'])).rejects.toMatchObject({ code: -32300 })
  await Promise.resolve()
  c.probe()
  expect(requests(t).map((r) => r.method)).toEqual(['send_input', 'ping'])
  await vi.advanceTimersByTimeAsync(5_000)
  expect(t.resets).toBe(1)
  await send
})

async function makeDiscoveryTransport(
  methods: string[],
  opts?: { minor?: number; plugins?: string[]; tamperHash?: boolean },
): Promise<Fake> {
  const minor = opts?.minor ?? 0
  const plugins = opts?.plugins ?? []
  const doc = {
    openrpc: '1.3.2' as const,
    info: { title: 'theuth', version: '1.0.0' },
    methods: methods.map((name) => ({
      name,
      params: [],
      result: { schema: true, 'x-theuth-receiverSchema': true },
    })),
    components: { schemas: {} },
    'x-theuth': {
      protocolVersion: { major: 1, minor },
      plugins,
      events: [],
      subscriptions: [],
    },
  }
  const raw = JSON.stringify(doc)
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(raw))
  const computedHash = Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('')
  const schemaHash = opts?.tamperHash ? '0'.repeat(64) : computedHash
  const capabilities = {
    serverVersion: '1.0.0',
    protocolVersion: { major: 1, minor },
    schemaHash,
    plugins: plugins.map((name) => ({ name })),
  }
  class ReadyFake extends Fake {
    override send(text: string): void {
      this.sent.push(text)
      const req = JSON.parse(text) as Request
      if (req.method === 'rpc.capabilities') {
        reply(this, { id: req.id, result: capabilities })
      } else if (req.method === 'rpc.discover') {
        reply(this, { id: req.id, result: doc })
      }
    }
  }
  return new ReadyFake()
}

test('a -32601 error for a method advertised in rpc.discover does not poison hub availability', async () => {
  const t = await makeDiscoveryTransport(['engine_shell'])
  const c = new RpcClient(t)
  t.state('open')
  await vi.waitFor(() => expect(c.discovery.phase).toBe('ready'))

  const first = c.call('engine_shell', ['old-peer', 'main'])
  const firstReq = await vi.waitFor(() => {
    const req = requests(t).find((r) => r.method === 'engine_shell')
    expect(req).toBeDefined()
    return req!
  })
  reply(t, { id: firstReq.id, error: { code: -32601, message: 'Method not found' } })
  await expect(first).rejects.toMatchObject({ code: -32601 })
  expect(c.discovery.unavailable.has('engine_shell')).toBe(false)

  const second = c.call('engine_shell', ['mac-hub', 'main'])
  const secondReq = await vi.waitFor(() => {
    const reqs = requests(t).filter((r) => r.method === 'engine_shell')
    expect(reqs).toHaveLength(2)
    return reqs[1]!
  })
  reply(t, { id: secondReq.id, result: { ok: true } })
  await expect(second).resolves.toEqual({ ok: true })
  c.close()
})

test('a -32601 error for a method NOT advertised in rpc.discover still marks it unavailable', async () => {
  const t = await makeDiscoveryTransport(['engine_shell'])
  const c = new RpcClient(t)
  t.state('open')
  await vi.waitFor(() => expect(c.discovery.phase).toBe('ready'))

  c.probe()
  const pingReq = requests(t).find((r) => r.method === 'ping')
  expect(pingReq).toBeDefined()
  reply(t, { id: pingReq!.id, error: { code: -32601, message: 'Method not found' } })
  expect(c.discovery.unavailable.has('ping')).toBe(true)
  c.close()
})

test('cross-window discovery cache: cold miss fetches rpc.discover, warm pop-out skips rpc.discover via IndexedDB', async () => {
  vi.useRealTimers()
  vi.stubGlobal('indexedDB', new IDBFactory())

  // Window 1: cold miss -> calls rpc.capabilities and rpc.discover.
  const t1 = await makeDiscoveryTransport(['engine_shell', 'ping'], { plugins: ['alpha'] })
  const c1 = new RpcClient(t1)
  t1.state('open')
  await vi.waitFor(() => expect(c1.discovery.phase).toBe('ready'))
  expect(t1.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities', 'rpc.discover'])
  await sharedDiscoveryCache.flush()
  c1.close()

  // Simulate a new pop-out WebviewWindow: empty in-memory cache, same IndexedDB origin.
  sharedDiscoveryCache.clearMemory()

  const t2 = await makeDiscoveryTransport(['engine_shell', 'ping'], { plugins: ['alpha'] })
  const c2 = new RpcClient(t2)
  t2.state('open')
  await vi.waitFor(() => expect(c2.discovery.phase).toBe('ready'))
  // Still calls rpc.capabilities, completely skips rpc.discover!
  expect(t2.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities'])
  expect(c2.discovery.document?.methods.map((m) => m.name)).toEqual(['engine_shell', 'ping'])
  c2.close()
})

test('discovery cache misses on schemaHash, protocolVersion, or plugin change and never reuses stale docs', async () => {
  vi.useRealTimers()
  vi.stubGlobal('indexedDB', new IDBFactory())

  const t1 = await makeDiscoveryTransport(['method_a'], { minor: 0, plugins: ['alpha'] })
  const c1 = new RpcClient(t1)
  t1.state('open')
  await vi.waitFor(() => expect(c1.discovery.phase).toBe('ready'))
  await sharedDiscoveryCache.flush()
  c1.close()

  // New window connects to an engine with a different schemaHash (different methods).
  sharedDiscoveryCache.clearMemory()
  const t2 = await makeDiscoveryTransport(['method_b'], { minor: 0, plugins: ['alpha'] })
  const c2 = new RpcClient(t2)
  t2.state('open')
  await vi.waitFor(() => expect(c2.discovery.phase).toBe('ready'))
  expect(t2.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities', 'rpc.discover'])
  expect(c2.discovery.document?.methods.map((m) => m.name)).toEqual(['method_b'])
  await sharedDiscoveryCache.flush()
  c2.close()

  // Engine switches minor protocol version or plugin set -> misses and fetches fresh doc.
  sharedDiscoveryCache.clearMemory()
  const t3 = await makeDiscoveryTransport(['method_a'], { minor: 1, plugins: ['alpha', 'beta'] })
  const c3 = new RpcClient(t3)
  t3.state('open')
  await vi.waitFor(() => expect(c3.discovery.phase).toBe('ready'))
  expect(t3.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities', 'rpc.discover'])
  expect(c3.discovery.document?.['x-theuth'].protocolVersion.minor).toBe(1)
  expect(c3.discovery.document?.['x-theuth'].plugins).toEqual(['alpha', 'beta'])
  c3.close()
})

test('discovery falls back silently to rpc.discover when IndexedDB is unavailable or throws', async () => {
  vi.useRealTimers()
  vi.stubGlobal('indexedDB', {
    open: () => { throw new Error('SecurityError') },
  })

  const t = await makeDiscoveryTransport(['engine_shell'])
  const c = new RpcClient(t)
  t.state('open')
  await vi.waitFor(() => expect(c.discovery.phase).toBe('ready'))
  expect(t.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities', 'rpc.discover'])
  c.close()

  // Same-window memory cache still serves a subsequent client without needing IndexedDB.
  const tMem = await makeDiscoveryTransport(['engine_shell'])
  const cMem = new RpcClient(tMem)
  tMem.state('open')
  await vi.waitFor(() => expect(cMem.discovery.phase).toBe('ready'))
  expect(tMem.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities'])
  cMem.close()
})

test('a discovery response that fails hash verification is never cached', async () => {
  vi.useRealTimers()
  vi.stubGlobal('indexedDB', new IDBFactory())

  const bad = await makeDiscoveryTransport(['engine_shell'], { tamperHash: true })
  const cBad = new RpcClient(bad)
  bad.state('open')
  await vi.waitFor(() => expect(cBad.discovery.phase).toBe('failed'))
  await sharedDiscoveryCache.flush()
  cBad.close()

  // Even for the same tampered hash, nothing was cached, so a retry still calls rpc.discover.
  const retry = await makeDiscoveryTransport(['engine_shell'], { tamperHash: true })
  const cRetry = new RpcClient(retry)
  retry.state('open')
  await vi.waitFor(() => expect(cRetry.discovery.phase).toBe('failed'))
  expect(retry.sent.map((s) => (JSON.parse(s) as Request).method)).toEqual(['rpc.capabilities', 'rpc.discover'])
  cRetry.close()
})

test('254 P2: a `starting` reply is retried on the same socket until the engine answers', async () => {
  const t = new Fake()
  const c = new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  const call = c.call('list_sessions', [])
  await Promise.resolve()
  const first = requests(t).filter((r) => r.method === 'list_sessions')
  expect(first).toHaveLength(1)
  reply(t, { id: first[0]?.id, error: { code: -32003, message: 'starting: Starting agent', data: { phase: 'Starting agent' } } })
  await vi.advanceTimersByTimeAsync(300)
  const second = requests(t).filter((r) => r.method === 'list_sessions')
  expect(second).toHaveLength(2)
  reply(t, { id: second[1]?.id, result: [] })
  await expect(call).resolves.toEqual([])
})

test('254 P2: nothing is retried across a dropped socket (a failed start)', async () => {
  const t = new Fake()
  const c = new RpcClient(t)
  t.state('open')
  await vi.advanceTimersByTimeAsync(1)
  // The `starting` reply comes back, then the socket drops before the retry: the call fails with what it got.
  const call = expect(c.call('list_sessions', [])).rejects.toHaveProperty('code')
  await Promise.resolve()
  const first = requests(t).filter((r) => r.method === 'list_sessions')
  reply(t, { id: first[0]?.id, error: { code: -32003, message: 'starting: Starting agent' } })
  t.state('reconnecting')
  await vi.advanceTimersByTimeAsync(3_000)
  await call
  expect(requests(t).filter((r) => r.method === 'list_sessions')).toHaveLength(1)
})