// Design 251 §3: the guest WebSocket. The grant travels only inside the first frame (never in the URL); an abnormal
// close reconnects with jittered backoff and resumes with `after` = the last event seq seen; `closed` frames and the
// 4001–4005 close codes end the session for good.

import { type ClientFrame, type ClosedReason, LIMITS, reasonForClose, type ServerFrame, CLOSE } from './types'

export type SocketStatus = 'connecting' | 'open' | 'reconnecting'

export type SocketEvents = {
  frame: (f: ServerFrame) => void
  status: (s: SocketStatus) => void
  /** The share ended (or the protocol refused us); no reconnect follows. */
  closed: (reason: ClosedReason | 'refused') => void
  /** The engine did not accept the hello (unknown grant, e.g. after an engine restart): join again. */
  rejected: () => void
}

type WsLike = {
  readyState: number
  send(data: string): void
  close(code?: number): void
  onopen: (() => void) | null
  onmessage: ((e: { data: unknown }) => void) | null
  onclose: ((e: { code: number }) => void) | null
  onerror: (() => void) | null
}

export type SocketOptions = {
  url: string
  grant: string
  events: SocketEvents
  after?: number | null
  WebSocket?: new (url: string) => WsLike
  random?: () => number
}

const BASE_MS = 500
const CAP_MS = 15_000
const PING_MS = LIMITS.pingMs - 5_000

/** Delay before reconnect `attempt` (0-based): exponential from 0.5 s, ±20 % jitter, capped at 15 s. */
export function backoffMs(attempt: number, random: () => number = Math.random): number {
  const raw = Math.min(CAP_MS, BASE_MS * 2 ** Math.min(attempt, 10))
  return Math.min(CAP_MS, Math.round(raw * (0.8 + 0.4 * random())))
}

/** `wss://<host>/c/ws` from the page's own origin. */
export function socketUrl(loc: { protocol: string; host: string } = location): string {
  return `${loc.protocol === 'https:' ? 'wss:' : 'ws:'}//${loc.host}/c/ws`
}

export class GuestSocket {
  #o: SocketOptions
  #ws: WsLike | null = null
  #after: number | null
  #attempt = 0
  #welcomed = false
  #done = false
  #retry: ReturnType<typeof setTimeout> | undefined
  #ping: ReturnType<typeof setInterval> | undefined

  constructor(o: SocketOptions) {
    this.#o = o
    this.#after = o.after ?? null
  }

  get after(): number | null {
    return this.#after
  }

  start(): void {
    this.#done = false
    this.#connect()
  }

  stop(): void {
    this.#done = true
    this.#clear()
    this.#ws?.close(1000)
    this.#ws = null
  }

  /** Send one frame; `false` when the socket is not open (the caller keeps the user's text). */
  send(frame: Exclude<ClientFrame, { t: 'hello' }>): boolean {
    if (!this.#ws || this.#ws.readyState !== 1 || !this.#welcomed) return false
    this.#ws.send(JSON.stringify(frame))
    return true
  }

  /** Reconnect now (network back, tab visible) instead of waiting out the backoff. */
  nudge(): void {
    if (this.#done || this.#ws) return
    clearTimeout(this.#retry)
    this.#connect()
  }

  #clear() {
    clearTimeout(this.#retry)
    clearInterval(this.#ping)
  }

  #connect() {
    const Impl = this.#o.WebSocket ?? (globalThis.WebSocket as unknown as new (url: string) => WsLike)
    this.#welcomed = false
    this.#o.events.status(this.#attempt === 0 ? 'connecting' : 'reconnecting')
    const ws = new Impl(this.#o.url)
    this.#ws = ws
    ws.onopen = () => {
      ws.send(JSON.stringify({ t: 'hello', grant: this.#o.grant, after: this.#after } satisfies ClientFrame))
    }
    ws.onmessage = (e) => {
      if (typeof e.data !== 'string') return
      let f: ServerFrame
      try {
        f = JSON.parse(e.data) as ServerFrame
      } catch {
        return
      }
      this.#onFrame(f)
    }
    ws.onclose = (e) => this.#onClose(ws, e.code)
    ws.onerror = () => {}
  }

  #onFrame(f: ServerFrame) {
    if (f.t === 'welcome') {
      this.#welcomed = true
      this.#attempt = 0
      this.#after = Math.max(this.#after ?? f.seq, f.seq)
      clearInterval(this.#ping)
      this.#ping = setInterval(() => this.send({ t: 'ping' }), PING_MS)
      this.#o.events.status('open')
    } else if (f.t === 'event') {
      this.#after = Math.max(this.#after ?? f.seq, f.seq)
    } else if (f.t === 'closed') {
      this.#finish()
      this.#o.events.frame(f)
      this.#o.events.closed(f.reason)
      return
    }
    this.#o.events.frame(f)
  }

  #finish() {
    this.#done = true
    this.#clear()
  }

  #onClose(ws: WsLike, code: number) {
    if (ws !== this.#ws) return
    this.#ws = null
    clearInterval(this.#ping)
    if (this.#done) return
    const reason = reasonForClose(code)
    if (reason) {
      this.#finish()
      this.#o.events.closed(reason)
      return
    }
    if (code === CLOSE.no_hello && !this.#welcomed) {
      this.#finish()
      this.#o.events.rejected()
      return
    }
    if (code === CLOSE.refused) {
      this.#finish()
      this.#o.events.closed('refused')
      return
    }
    this.#o.events.status('reconnecting')
    this.#retry = setTimeout(() => this.#connect(), backoffMs(this.#attempt++, this.#o.random))
  }
}
