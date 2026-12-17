import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { backoffMs, GuestSocket, type SocketEvents } from './socket'
import type { ServerFrame } from './types'

class FakeWs {
  static all: FakeWs[] = []
  readyState = 0
  sent: unknown[] = []
  onopen: (() => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: { code: number }) => void) | null = null
  onerror: (() => void) | null = null
  constructor(readonly url: string) {
    FakeWs.all.push(this)
  }
  send(data: string) {
    this.sent.push(JSON.parse(data))
  }
  close() {
    this.readyState = 3
  }
  open() {
    this.readyState = 1
    this.onopen?.()
  }
  frame(f: ServerFrame) {
    this.onmessage?.({ data: JSON.stringify(f) })
  }
  drop(code: number) {
    this.readyState = 3
    this.onclose?.({ code })
  }
}

const welcome: ServerFrame = { t: 'welcome', guest: 'g_1', mode: 'observe', title: 't', expires_ms: 0, running: false, seq: 7, viewers: 1 }

function make() {
  const ev: SocketEvents = { frame: vi.fn(), status: vi.fn(), closed: vi.fn(), rejected: vi.fn() }
  const s = new GuestSocket({ url: 'wss://chat.x/c/ws', grant: 'GRANT', events: ev, WebSocket: FakeWs as never, random: () => 0.5 })
  return { s, ev, ws: () => FakeWs.all.at(-1)! }
}

beforeEach(() => {
  FakeWs.all = []
  vi.useFakeTimers()
})
afterEach(() => vi.useRealTimers())

describe('guest socket', () => {
  test('the grant travels only in the first frame, never in the URL', () => {
    const { s, ws } = make()
    s.start()
    ws().open()
    expect(ws().url).toBe('wss://chat.x/c/ws')
    expect(ws().sent[0]).toEqual({ t: 'hello', grant: 'GRANT', after: null })
  })

  test('an abnormal close reconnects with backoff and resumes after the last seq seen', () => {
    const { s, ev, ws } = make()
    s.start()
    ws().open()
    ws().frame(welcome)
    ws().frame({ t: 'event', seq: 9, ev: { kind: 'turn_finished' } })
    ws().drop(1006)
    expect(ev.status).toHaveBeenLastCalledWith('reconnecting')
    expect(FakeWs.all).toHaveLength(1)
    vi.advanceTimersByTime(backoffMs(0, () => 0.5))
    expect(FakeWs.all).toHaveLength(2)
    ws().open()
    expect(ws().sent[0]).toEqual({ t: 'hello', grant: 'GRANT', after: 9 })
  })

  test('backoff grows and is capped', () => {
    const r = () => 0.5
    expect(backoffMs(1, r)).toBeGreaterThan(backoffMs(0, r))
    expect(backoffMs(20, r)).toBeLessThanOrEqual(15_000)
  })

  test('a closed frame ends the session with its reason and never reconnects', () => {
    const { s, ev, ws } = make()
    s.start()
    ws().open()
    ws().frame(welcome)
    ws().frame({ t: 'closed', reason: 'revoked' })
    ws().drop(4001)
    vi.advanceTimersByTime(60_000)
    expect(ev.closed).toHaveBeenCalledWith('revoked')
    expect(ev.closed).toHaveBeenCalledTimes(1)
    expect(FakeWs.all).toHaveLength(1)
  })

  test('a 400x close code without a closed frame still maps to its reason', () => {
    const { s, ev, ws } = make()
    s.start()
    ws().open()
    ws().frame(welcome)
    ws().drop(4002)
    expect(ev.closed).toHaveBeenCalledWith('expired')
    vi.advanceTimersByTime(60_000)
    expect(FakeWs.all).toHaveLength(1)
  })

  test('a hello the engine does not accept (4401 before welcome) reports the grant as rejected', () => {
    const { s, ev, ws } = make()
    s.start()
    ws().open()
    ws().drop(4401)
    expect(ev.rejected).toHaveBeenCalled()
    vi.advanceTimersByTime(60_000)
    expect(FakeWs.all).toHaveLength(1)
  })

  test('pings at least every 25 s while open', () => {
    const { s, ws } = make()
    s.start()
    ws().open()
    ws().frame(welcome)
    vi.advanceTimersByTime(25_000)
    expect(ws().sent.filter((f) => (f as { t: string }).t === 'ping').length).toBeGreaterThanOrEqual(1)
  })

  test('stop closes without reconnecting', () => {
    const { s, ws } = make()
    s.start()
    ws().open()
    s.stop()
    ws().drop(1000)
    vi.advanceTimersByTime(60_000)
    expect(FakeWs.all).toHaveLength(1)
  })
})
