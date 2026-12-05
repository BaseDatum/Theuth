// Mode-3 Noise channel over the Link relay implementing noVNC's rawChannel contract
// (`send`, `close`, `binaryType`, `onerror`, `onmessage`, `onopen`, `onclose`, `protocol`, `readyState`).
// Connects to the paired engine over `/h/<engineId>`, completes IK with mode byte `3`, sends
// `{"engine": target}`, waits for `{"ok":true}` before firing `onopen`, then pumps raw RFB
// binary frames both ways inside Noise transport records.

import { type Engine, useEngines } from './engines'
import { CLOSE_REASON, CLOSE_REFUSED, Reassembler, decodeFrame, encodeData, splitRecords } from './frames'
import { type Identity, getIdentity, isValidMldsaPub, isValidMlkemPub, unb64url } from './keys'
import {
  type Initiator,
  type Session,
  buildDeviceAuth,
  handshakeIK,
  handshakeV2Session,
  handshakeV3Session,
  prologue,
  verifyEngineAuth,
} from './noise'
import { type LinkOptions, SUBPROTOCOLS, wsUrl } from './pairing'
import { CONNECT_MS, HANDSHAKE_MS, type SessionHello } from './transport'

const MODE_DESKTOP = 3
const EMPTY = new Uint8Array(0)
const utf8 = new TextEncoder()
const text = new TextDecoder()

const STATE_CONNECTING = 0
const STATE_OPEN = 1
const STATE_CLOSED = 3

/** Shown when the connected engine answers mode 3 with `CLOSE_REFUSED` after IK msg2. */
export const UPDATE_ENGINE_REASON = 'Update the connected engine to view desktops remotely'

export type DesktopChannelFailure = {
  reason: string
  permanent: boolean
}

export type LinkDesktopOptions = LinkOptions & {
  connectMs?: number
  handshakeMs?: number
  onFail?: (failure: DesktopChannelFailure) => void
}

type DesktopAck = { ok?: boolean; error?: string }

function toExactArrayBuffer(bytes: Uint8Array<ArrayBuffer>): ArrayBuffer {
  if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) return bytes.buffer
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)
}

export class LinkDesktopChannel {
  binaryType: BinaryType = 'arraybuffer'
  protocol = 'binary'
  onopen: ((ev: Event) => void) | null = null
  onmessage: ((ev: MessageEvent) => void) | null = null
  onerror: ((ev: Event) => void) | null = null
  onclose: ((ev: CloseEvent) => void) | null = null

  /** Set when the channel failed with a known reason (read by `useRfb` on `disconnect`). */
  failure: DesktopChannelFailure | null = null

  readonly engine: Engine
  readonly #targetEngine: string | null
  readonly #opts: LinkDesktopOptions
  #readyState = STATE_CONNECTING
  #ws: WebSocket | null = null
  #hs: Initiator | null = null
  #hsV3: { rsMldsa: Uint8Array<ArrayBuffer>; identity: Identity } | null = null
  #pendingAuth: { session: Session; hello: SessionHello; rsMldsa: Uint8Array<ArrayBuffer>; identity: Identity } | null = null
  #session: Session | null = null
  #sessionV3 = false
  #acked = false
  #asm = new Reassembler()
  /** Strictly serialises Noise decrypt/reassembly and encrypt/send so nonces stay in lockstep. */
  #inbound: Promise<void> = Promise.resolve()
  #outbound: Promise<void> = Promise.resolve()
  #watch: ReturnType<typeof setTimeout> | undefined
  #closed = false
  #closeFired = false
  #cookieRefreshed = false

  constructor(engine: Engine, targetEngine: string | null, opts: LinkDesktopOptions = {}) {
    this.engine = engine
    this.#targetEngine = targetEngine
    this.#opts = opts
    // Defer socket creation past `new RFB(...)`'s synchronous `Websock.attach(this)` so handlers are wired first.
    queueMicrotask(() => {
      if (!this.#closed) void this.#open()
    })
  }

  get readyState(): number {
    return this.#readyState
  }

  send(data: ArrayBuffer | ArrayBufferView | string): void {
    if (this.#closed || this.#readyState !== STATE_OPEN || !this.#acked) return
    let copy: Uint8Array<ArrayBuffer>
    if (data instanceof ArrayBuffer) {
      copy = new Uint8Array(data.slice(0))
    } else if (ArrayBuffer.isView(data)) {
      // Copy synchronously: noVNC resets and reuses its send queue buffer immediately after calling send().
      copy = new Uint8Array(data.byteLength)
      copy.set(new Uint8Array(data.buffer, data.byteOffset, data.byteLength))
    } else {
      copy = utf8.encode(data)
    }
    this.#enqueueSend(copy)
  }

  close(code = 1000, reason = ''): void {
    if (this.#closed) return
    this.#closed = true
    this.#disarm()
    this.#readyState = STATE_CLOSED
    const ws = this.#ws
    this.#ws = null
    if (ws) {
      ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null
      try {
        ws.close(code === 1000 ? 1000 : 1000)
      } catch {
        // Ignore invalid close state errors from underlying WebSocket implementations.
      }
    }
    this.#drop()
    queueMicrotask(() => this.#emitClose(code, reason, true))
  }

  #enqueueSend(plain: Uint8Array<ArrayBuffer>): void {
    this.#outbound = this.#outbound
      .then(async () => {
        const s = this.#session
        const ws = this.#ws
        if (this.#closed || !s || !ws) return
        for (const rec of splitRecords(plain)) {
          const ct = await s.send.encrypt(EMPTY, rec)
          if (this.#closed || this.#ws !== ws) return
          ws.send(encodeData(ct))
        }
      })
      .catch((e) => {
        if (!this.#closed) this.#fail(e instanceof Error ? e.message : 'Desktop send failed', false)
      })
  }

  #disarm(): void {
    clearTimeout(this.#watch)
    this.#watch = undefined
  }

  #arm(ws: WebSocket, ms: number, reason: string): void {
    this.#disarm()
    this.#watch = setTimeout(() => {
      this.#watch = undefined
      if (this.#ws !== ws || this.#closed) return
      this.#fail(reason, false)
    }, ms)
  }

  #drop(): void {
    this.#session = null
    this.#sessionV3 = false
    this.#hs = null
    this.#hsV3 = null
    this.#pendingAuth = null
    this.#acked = false
    this.#asm.reset()
  }

  #emitClose(code: number, reason: string, wasClean: boolean): void {
    if (this.#closeFired) return
    this.#closeFired = true
    this.#readyState = STATE_CLOSED
    this.onclose?.({ code, reason, wasClean } as CloseEvent)
  }

  #fail(reason: string, permanent: boolean): void {
    if (this.#closed) return
    this.#closed = true
    this.#disarm()
    if (!this.failure) {
      this.failure = { reason, permanent }
      this.#opts.onFail?.(this.failure)
    }
    const ws = this.#ws
    this.#ws = null
    if (ws) {
      ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null
      try {
        ws.close(1000)
      } catch {
        // Ignore already-closed WebSocket.
      }
    }
    this.#drop()
    this.#readyState = STATE_CLOSED
    this.onerror?.(new Event('error'))
    this.#emitClose(permanent ? 4000 : 1006, reason, false)
  }

  async #open(): Promise<void> {
    if (this.#closed) return
    const WS = this.#opts.ws ?? globalThis.WebSocket
    let ws: WebSocket
    try {
      ws = new WS(wsUrl(this.engine), [...SUBPROTOCOLS])
    } catch (e) {
      this.#fail(e instanceof Error ? e.message : 'Could not open relay socket', false)
      return
    }
    ws.binaryType = 'arraybuffer'
    this.#ws = ws
    let opened = false
    ws.onopen = () => {
      opened = true
    }
    ws.onmessage = (m) => {
      if (!(m.data instanceof ArrayBuffer)) return
      const bytes = new Uint8Array(m.data)
      this.#inbound = this.#inbound
        .then(() => this.#frame(ws, bytes))
        .catch((e) => {
          if (this.#ws === ws && !this.#closed) {
            this.#fail(e instanceof Error ? e.message : 'Desktop channel error', false)
          }
        })
    }
    ws.onclose = () => {
      if (this.#ws !== ws || this.#closed) return
      this.#ws = null
      this.#disarm()
      // Same-origin relay upgrade refused (stale `__Host-link` cookie after relay restart): refresh once and retry.
      if (!opened && !this.#cookieRefreshed && globalThis.location?.host === this.engine.relayHost) {
        this.#cookieRefreshed = true
        void fetch('/', { cache: 'no-store' })
          .catch(() => undefined)
          .then(() => {
            if (!this.#closed) void this.#open()
          })
        return
      }
      const wasOpen = this.#acked
      this.#drop()
      this.#closed = true
      this.#readyState = STATE_CLOSED
      if (!wasOpen && !this.failure) {
        this.failure = { reason: opened ? 'Desktop connection closed' : 'Relay unreachable', permanent: false }
        this.#opts.onFail?.(this.failure)
      }
      this.#emitClose(1006, this.failure?.reason ?? '', false)
    }
    this.#arm(ws, this.#opts.connectMs ?? CONNECT_MS, 'Timed out reaching relay')
  }

  async #frame(ws: WebSocket, bytes: Uint8Array<ArrayBuffer>): Promise<void> {
    const f = decodeFrame(bytes)
    if (!f || this.#ws !== ws || this.#closed) return

    if (f.op === 'presence') {
      if (f.online) {
        this.#arm(ws, this.#opts.handshakeMs ?? HANDSHAKE_MS, 'Timed out waiting for desktop handshake')
        const identity = await (this.#opts.identity ?? getIdentity)(this.engine.kind === 'mesh' ? this.engine.id : undefined)
        if (this.#ws !== ws || this.#closed) return
        this.#drop()
        const rs = unb64url(this.engine.id) as Uint8Array<ArrayBuffer>
        const storedEngine = useEngines.getState().engines.find((h) => h.id === this.engine.id)
        const pinnedMlkem = storedEngine?.mlkemPub ?? this.engine.mlkemPub
        const pinnedMldsa = storedEngine?.mldsaPub ?? this.engine.mldsaPub
        if (pinnedMldsa !== undefined) {
          if (pinnedMlkem === undefined) {
            this.#fail('Missing stored ML-KEM public key', true)
            return
          }
          const rsMlkem = unb64url(pinnedMlkem)
          if (!rsMlkem || !isValidMlkemPub(rsMlkem)) {
            this.#fail('Invalid stored ML-KEM public key', true)
            return
          }
          const rsMldsa = unb64url(pinnedMldsa)
          if (!rsMldsa || !isValidMldsaPub(rsMldsa)) {
            this.#fail('Invalid stored ML-DSA public key', true)
            return
          }
          this.#hsV3 = { rsMldsa, identity }
          this.#hs = await handshakeV3Session({ s: identity, rs, rsMlkem, rsMldsa, mode: MODE_DESKTOP })
        } else if (pinnedMlkem !== undefined) {
          const rsMlkem = unb64url(pinnedMlkem)
          if (!rsMlkem || !isValidMlkemPub(rsMlkem)) {
            this.#fail('Invalid stored ML-KEM public key', true)
            return
          }
          this.#hsV3 = null
          this.#hs = await handshakeV2Session({ s: identity, rs, rsMlkem, mode: MODE_DESKTOP })
        } else {
          this.#hsV3 = null
          this.#hs = await handshakeIK({
            s: identity,
            rs,
            prologue: prologue(this.engine.id),
            payload: Uint8Array.of(MODE_DESKTOP),
          })
        }
        if (this.#ws !== ws || this.#closed) return
        ws.send(encodeData(this.#hs.message))
      } else {
        this.#fail('Connected engine is offline', false)
      }
      return
    }

    if (f.op === 'close') {
      this.#opts.onClose?.(f.reason)
      if (f.reason === CLOSE_REFUSED) {
        if (this.#session && !this.#acked) {
          this.#fail(this.#sessionV3 ? 'Desktop connection refused by engine' : UPDATE_ENGINE_REASON, true)
        } else if (this.#hs || this.#pendingAuth) {
          this.#fail('Desktop connection refused by engine', true)
        } else {
          this.#fail('Desktop stream rejected by engine', true)
        }
      } else if (this.#acked) {
        // Normal remote close after open (e.g. desktop exited or uplink dropped): let useRfb reconnect cleanly.
        this.#closed = true
        this.#disarm()
        this.#ws = null
        ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null
        try {
          ws.close(1000)
        } catch {
          // Ignore.
        }
        this.#drop()
        this.#readyState = STATE_CLOSED
        this.#emitClose(1000, CLOSE_REASON[f.reason] ?? 'closed', true)
      } else {
        this.#fail(CLOSE_REASON[f.reason] ?? 'Desktop connection closed', false)
      }
      return
    }

    // OP_DATA
    if (this.#session) {
      const plain = await this.#session.recv.decrypt(EMPTY, f.payload)
      if (this.#ws !== ws || this.#closed) return
      const whole = this.#asm.push(plain)
      if (!whole) return
      if (!this.#acked) {
        let ack: DesktopAck
        try {
          ack = JSON.parse(text.decode(whole)) as DesktopAck
        } catch {
          this.#fail('Unexpected desktop handshake response', true)
          return
        }
        if (ack.ok === true) {
          this.#disarm()
          this.#acked = true
          this.#readyState = STATE_OPEN
          this.onopen?.(new Event('open'))
        } else {
          this.#fail(typeof ack.error === 'string' && ack.error ? ack.error : 'Could not open desktop', true)
        }
        return
      }
      this.onmessage?.({ data: toExactArrayBuffer(whole) } as MessageEvent)
      return
    }

    if (this.#pendingAuth) {
      const pendingAuth = this.#pendingAuth
      this.#pendingAuth = null
      try {
        const authPt = await pendingAuth.session.recv.decrypt(EMPTY, f.payload)
        if (this.#ws !== ws || this.#closed) return
        await verifyEngineAuth(authPt, pendingAuth.session.handshakeHash, {
          mode: 'session',
          pinnedMldsaPub: pendingAuth.rsMldsa,
        })
      } catch (e) {
        if (this.#ws === ws && !this.#closed) {
          this.#fail(e instanceof Error ? e.message : 'Engine authentication failed', true)
        }
        return
      }
      if (this.#ws !== ws || this.#closed) return
      // EngineAuth verified over final h: send DeviceAuth as initiator nonce 0, then pipeline mode-3 open request on nonce 1.
      const needPk = pendingAuth.hello.need_mldsa_pub === true
      const deviceAuthPt = buildDeviceAuth(
        pendingAuth.session.handshakeHash,
        pendingAuth.identity.mldsaSecret,
        needPk ? { pk: pendingAuth.identity.mldsaPub } : undefined,
      )
      const deviceAuthCt = await pendingAuth.session.send.encrypt(EMPTY, deviceAuthPt)
      if (this.#ws !== ws || this.#closed) return
      ws.send(encodeData(deviceAuthCt))
      this.#session = pendingAuth.session
      this.#sessionV3 = true
      this.#enqueueSend(utf8.encode(JSON.stringify({ engine: this.#targetEngine })))
      return
    }

    if (this.#hs) {
      const hs = this.#hs
      const hsV3 = this.#hsV3
      this.#hs = null
      this.#hsV3 = null
      const session = await hs.finish(f.payload)
      if (this.#ws !== ws || this.#closed) return
      if (hsV3) {
        let hello: SessionHello = { name: '', version: '' }
        try {
          hello = JSON.parse(text.decode(session.payload)) as SessionHello
        } catch {
          // Keep default empty hello if unparseable; EngineAuth still authenticates h.
        }
        this.#pendingAuth = { session, hello, rsMldsa: hsV3.rsMldsa, identity: hsV3.identity }
        return
      }
      this.#session = session
      // Send the mode-3 open request targeting the desired engine (or null for the connected engine itself).
      this.#enqueueSend(utf8.encode(JSON.stringify({ engine: this.#targetEngine })))
    }
  }
}
