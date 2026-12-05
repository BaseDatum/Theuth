// Pairing string parsing (31 §4.4) and the pairing handshake (§4.3): IKpsk2
// with the one-time secret, then one transport record so the engine enrols us.

import { container } from '@/lib/platform'
import { CLOSE_REASON, Reassembler, decodeFrame, encodeData, splitRecords } from './frames'
import { type Engine, useEngines } from './engines'
import { type Identity, b64url, getIdentity, isValidMlkemPub, unb64url } from './keys'
import { type Session, handshakeIKpsk2, handshakeV2Pair, prologue } from './noise'

/** Everything the string carries plus the derived relay socket location. */
export type PairingKey = {
  relayHost: string
  secure: boolean
  enginePub: Uint8Array<ArrayBuffer>
  /** What we dial: an engine id, or the mesh device id when `pending` is set. */
  engineId: string
  secret: Uint8Array<ArrayBuffer>
  name: string
  /** The `pending` row id of a mesh pairing (69 decision 4): sent in `PairHello`. */
  pending?: string
  /** Responder's ML-KEM-768 encapsulation key (1,184 bytes) from a `#2.` pairing string (241 §4.1). */
  mlkemPub?: Uint8Array<ArrayBuffer>
}

/** WebSocket subprotocols offered to the relay, newest first (241 §4.1). */
export const SUBPROTOCOL = 'theuth-link-1'
export const SUBPROTOCOL_V2 = 'theuth-link-2'
export const SUBPROTOCOLS = [SUBPROTOCOL_V2, SUBPROTOCOL] as const

/** Test/script seams: a WebSocket constructor and a device identity (the script has no IndexedDB); `onClose` sees every relay `CLOSE` reason (the guest page keys its copy on `3`). */
export type LinkOptions = {
  ws?: typeof WebSocket
  identity?: (meshId?: string) => Promise<Identity>
  onClose?: (reason: number) => void
}

/** `wss|ws://<relayHost>/h/<engine id>`. */
export const wsUrl = (h: Pick<Engine, 'relayHost' | 'secure' | 'id'>): string => `${h.secure ? 'wss' : 'ws'}://${h.relayHost}/h/${h.id}`

/**
 * Parse a v1 (`#1.<keys>.<name>[.<pending>]`, 3 or 4 parts) or v2
 * (`#2.<keys>.<name>[.<pending>].<mlkem_pub>`, 4 or 5 parts) pairing string
 * (or the bare fragment without URL, using the page's own origin); anything else is `null`.
 */
export function parsePairingKey(s: string): PairingKey | null {
  let relayHost: string | undefined
  let secure = true
  let frag = s.trim()
  if (/^https?:\/\//i.test(frag)) {
    let u: URL
    try {
      u = new URL(frag)
    } catch {
      return null
    }
    if (u.pathname !== '/link' || !u.hash) return null
    relayHost = u.host
    secure = u.protocol === 'https:'
    frag = u.hash.slice(1)
  } else if (typeof location !== 'undefined' && location.host) {
    relayHost = location.host
    secure = location.protocol === 'https:'
  }
  if (!relayHost) return null
  const parts = frag.split('.')
  const ver = parts[0]
  if (ver !== '1' && ver !== '2') return null
  if (ver === '1' && parts.length !== 3 && parts.length !== 4) return null
  if (ver === '2' && parts.length !== 4 && parts.length !== 5) return null
  const keys = unb64url(parts[1] as string)
  const name = unb64url(parts[2] as string)
  if (!keys || keys.length !== 64 || !name) return null
  const enginePub = keys.slice(0, 32)
  const k: PairingKey = { relayHost, secure, enginePub, engineId: b64url(enginePub), secret: keys.slice(32), name: new TextDecoder().decode(name) }
  const hasPending = (ver === '1' && parts.length === 4) || (ver === '2' && parts.length === 5)
  if (hasPending) {
    const pending = unb64url(parts[3] as string)
    if (!pending || pending.length === 0) return null
    k.pending = new TextDecoder().decode(pending)
  }
  if (ver === '2') {
    const mlkemPub = unb64url(parts[parts.length - 1] as string)
    if (!mlkemPub || !isValidMlkemPub(mlkemPub)) return null
    k.mlkemPub = mlkemPub
  }
  return k
}

/** Binary frames from one relay socket as an awaitable queue. */
export class FrameQueue {
  #queue: Uint8Array<ArrayBuffer>[] = []
  #waiter: ((f: Uint8Array<ArrayBuffer> | null) => void) | null = null
  #closed = false

  constructor(readonly ws: WebSocket) {
    ws.binaryType = 'arraybuffer'
    ws.onmessage = (m) => {
      if (!(m.data instanceof ArrayBuffer)) return
      const bytes = new Uint8Array(m.data)
      if (this.#waiter) {
        const w = this.#waiter
        this.#waiter = null
        w(bytes)
      } else this.#queue.push(bytes)
    }
    ws.onclose = ws.onerror = () => {
      this.#closed = true
      this.#waiter?.(null)
      this.#waiter = null
    }
  }

  /** Next frame, `null` once the socket closed; rejects with `timeoutError` after `ms`. */
  next(ms: number, timeoutError: string): Promise<Uint8Array<ArrayBuffer> | null> {
    const queued = this.#queue.shift()
    if (queued) return Promise.resolve(queued)
    if (this.#closed) return Promise.resolve(null)
    const { promise, resolve, reject } = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>()
    const t = setTimeout(() => {
      this.#waiter = null
      reject(new Error(timeoutError))
    }, ms)
    this.#waiter = (f) => {
      clearTimeout(t)
      resolve(f)
    }
    return promise
  }
}

/** `new WS(url, [...SUBPROTOCOLS])`, resolved once open; rejects with `relay unreachable`. */
export function openSocket(url: string, WS: typeof WebSocket = globalThis.WebSocket): Promise<WebSocket> {
  const { promise, resolve, reject } = Promise.withResolvers<WebSocket>()
  const ws = new WS(url, [...SUBPROTOCOLS])
  ws.binaryType = 'arraybuffer'
  ws.onopen = () => resolve(ws)
  ws.onerror = ws.onclose = () => reject(new Error('relay unreachable'))
  return promise
}

const PRESENCE_WAIT_MS = 10_000
const REPLY_WAIT_MS = 15_000
/** The first transport record: any request works; `info` also confirms the RPC path end to end. */
const FIRST_REQUEST = '{"jsonrpc":"2.0","id":1,"method":"info","params":[]}'

/**
 * Pair with the engine in `key`: wait for it to be online, run v2 hybrid `IKpsk2`
 * (when `#2.` carries `mlkemPub`, else link-1 `IKpsk2`) with `{ name, platform, pending?, mlkem_pub }`,
 * read `PairAccept`, send one `info` request (the record that enrols us) and await its reply.
 * Adds the engine to the store and returns it. Mesh keys pair this device's per-mesh identity (69 §4).
 * Throws `Error('expired or used key' | 'node offline' | 'relay unreachable')`.
 */
export async function pair(key: string, deviceName: string, opts: LinkOptions = {}): Promise<Engine> {
  const k = parsePairingKey(key)
  if (!k) throw new Error('expired or used key')
  const identity = await (opts.identity ?? getIdentity)(k.pending === undefined ? undefined : k.engineId)
  const ws = await openSocket(wsUrl({ relayHost: k.relayHost, secure: k.secure, id: k.engineId }), opts.ws)
  const frames = new FrameQueue(ws)
  try {
    // Relay sends PRESENCE on connect; parked while the engine is offline.
    for (;;) {
      const f = await frames.next(PRESENCE_WAIT_MS, 'node offline')
      if (!f) throw new Error('relay unreachable')
      const d = decodeFrame(f)
      if (d?.op === 'presence' && d.online) break
      if (d?.op === 'close') throw new Error(`relay closed: ${CLOSE_REASON[d.reason] ?? d.reason}`)
    }
    const hello = new TextEncoder().encode(
      JSON.stringify({
        name: deviceName,
        platform: container(),
        ...(k.pending !== undefined ? { pending: k.pending } : {}),
        mlkem_pub: b64url(identity.mlkemPub),
      }),
    )
    const hs = k.mlkemPub
      ? await handshakeV2Pair({
          s: identity,
          rs: k.enginePub,
          rsMlkem: k.mlkemPub,
          pairingPsk: k.secret,
          hello,
        })
      : await handshakeIKpsk2(
          {
            s: identity,
            rs: k.enginePub,
            prologue: prologue(k.engineId),
            payload: hello,
          },
          k.secret,
        )
    ws.send(encodeData(hs.message))
    const msg2 = await nextData(frames, 'expired or used key')
    let session: Session
    try {
      session = await hs.finish(msg2)
    } catch {
      throw new Error('expired or used key')
    }
    const accept = JSON.parse(new TextDecoder().decode(session.payload)) as { name?: string }
    // First transport record proves we hold the secret; the engine enrols us on decrypt.
    const [record] = splitRecords(new TextEncoder().encode(FIRST_REQUEST))
    ws.send(encodeData(await session.send.encrypt(new Uint8Array(), record as Uint8Array<ArrayBuffer>)))
    const reply = new Reassembler().push(await session.recv.decrypt(new Uint8Array(), await nextData(frames, 'node offline')))
    const parsed = JSON.parse(new TextDecoder().decode(reply ?? new Uint8Array())) as { error?: { message: string } }
    if (parsed.error) throw new Error(parsed.error.message)
    const now = Date.now()
    const { engines, add } = useEngines.getState()
    const h: Engine = {
      id: k.engineId,
      name: accept.name || k.name,
      relayHost: k.relayHost,
      secure: k.secure,
      pairedAt: now,
      lastSeen: now,
      order: engines.reduce((m, x) => Math.max(m, x.order + 1), 0),
      kind: k.pending === undefined ? 'engine' : 'mesh',
    }
    if (h.kind === 'mesh') h.meshName = k.name
    if (k.mlkemPub) h.mlkemPub = b64url(k.mlkemPub)
    add(h)
    return h
  } finally {
    ws.close(1000)
  }
}

/** The next `DATA` payload; `CLOSE` (the engine refused us) or socket loss → `Error(refusedError)`. */
async function nextData(frames: FrameQueue, refusedError: string): Promise<Uint8Array<ArrayBuffer>> {
  for (;;) {
    const f = await frames.next(REPLY_WAIT_MS, refusedError)
    if (!f) throw new Error(refusedError)
    const d = decodeFrame(f)
    if (d?.op === 'data') return d.payload
    if (d?.op === 'close') throw new Error(refusedError)
    if (d?.op === 'presence' && !d.online) throw new Error('node offline')
  }
}
