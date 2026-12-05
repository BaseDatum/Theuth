// `parsePairingKey` cases, then pairing and a session over an in-process fake
// relay + engine (Noise responder built from the same primitives, so this is a
// protocol-flow check; the byte-level check against published vectors is noise.test.ts).
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { expect, test, vi } from 'vitest'
import { RpcClient } from '@/rpc/client'
import { OP_PRESENCE, Reassembler, decodeFrame, encodeData, recordMax, splitRecords } from './frames'
import { useEngines } from './engines'
import { type Identity, MLKEM768_CT_LEN, b64url, generateIdentity, isValidMldsaPub, isValidMlkemPub, mldsaKeypairFromSeed, mlkemKeypairFromSeed, unb64url } from './keys'
import {
  type CipherState,
  LINK2_INFO_PAIR,
  LINK2_INFO_SESSION,
  LINK2_KIND_PAIR,
  LINK2_KIND_SESSION,
  LINK2_SALT,
  LINK3_INFO_PAIR,
  LINK3_INFO_SESSION,
  LINK3_KIND_PAIR,
  LINK3_KIND_SESSION,
  LINK3_SALT,
  SymmetricState,
  buildEngineAuth,
  concat,
  dh,
  hkdfSha256,
  prologue,
  prologueV2,
  prologueV3,
  sha256,
  verifyDeviceAuth,
} from './noise'
import { SUBPROTOCOLS, pair, parsePairingKey } from './pairing'
import { LinkTransport } from './transport'

const utf8 = new TextEncoder()
const text = new TextDecoder()
const EMPTY = new Uint8Array(0)

test('parsePairingKey: full URL, scheme → secure, bare form needs an origin, junk is null', () => {
  const pub = new Uint8Array(32).fill(1)
  const secret = new Uint8Array(32).fill(2)
  const frag = `1.${b64url(concat(pub, secret))}.${b64url(utf8.encode('Studio Mac'))}`
  const k = parsePairingKey(`https://relay.example.com:8787/link#${frag}`)
  expect(k).toMatchObject({ relayHost: 'relay.example.com:8787', secure: true, name: 'Studio Mac', engineId: b64url(pub) })
  expect(k?.enginePub).toEqual(pub)
  expect(k?.secret).toEqual(secret)
  expect(k?.pending).toBeUndefined()
  expect(parsePairingKey(`http://localhost:8787/link#${frag}`)).toMatchObject({ relayHost: 'localhost:8787', secure: false })
  expect(parsePairingKey(` ${frag} `)).toBeNull() // no `location` under node
  expect(parsePairingKey(`https://relay.example.com/other#${frag}`)).toBeNull()
  expect(parsePairingKey(`https://relay.example.com/link#2.${frag.slice(2)}`)).toBeNull()
  expect(parsePairingKey(`https://relay.example.com/link#1.${b64url(pub)}.${b64url(utf8.encode('x'))}`)).toBeNull()
  expect(parsePairingKey('https://relay.example.com/link')).toBeNull()
  expect(parsePairingKey('nonsense')).toBeNull()
})

test('parsePairingKey: a 4th part is the pending id of a mesh pairing (69 §5); 5 parts or junk there is not a key', () => {
  const pub = new Uint8Array(32).fill(1)
  const secret = new Uint8Array(32).fill(2)
  // The contract's example: name `work`, pending `AbC-_123`.
  const s = `https://relay.example/link#1.${b64url(concat(pub, secret))}.d29yaw.QWJDLV8xMjM`
  expect(parsePairingKey(s)).toMatchObject({ relayHost: 'relay.example', secure: true, name: 'work', engineId: b64url(pub), pending: 'AbC-_123' })
  expect(parsePairingKey(`${s}.QQ`)).toBeNull()
  expect(parsePairingKey(`${s.slice(0, -'QWJDLV8xMjM'.length)}not/base64url`)).toBeNull()
  expect(parsePairingKey(`${s.slice(0, -'QWJDLV8xMjM'.length)}`)).toBeNull() // empty 4th part
})

test('parsePairingKey: #2. pairing strings (4-part engine and 5-part mesh) validate 1184-byte ML-KEM-768 pubkey', () => {
  const pub = new Uint8Array(32).fill(1)
  const secret = new Uint8Array(32).fill(2)
  const { mlkemPub } = mlkemKeypairFromSeed(new Uint8Array(64).fill(5))
  const mlkemB64 = b64url(mlkemPub)
  const keysB64 = b64url(concat(pub, secret))
  const nameB64 = b64url(utf8.encode('Studio Mac'))

  // 4 parts = v2 engine pairing
  const eng = parsePairingKey(`https://relay.example.com:8787/link#2.${keysB64}.${nameB64}.${mlkemB64}`)
  expect(eng).toMatchObject({ relayHost: 'relay.example.com:8787', secure: true, name: 'Studio Mac', engineId: b64url(pub) })
  expect(eng?.pending).toBeUndefined()
  expect(eng?.mlkemPub).toEqual(mlkemPub)

  // 5 parts = v2 mesh pairing
  const pendingB64 = b64url(utf8.encode('AbC-_123'))
  const mesh = parsePairingKey(`http://localhost:8787/link#2.${keysB64}.d29yaw.${pendingB64}.${mlkemB64}`)
  expect(mesh).toMatchObject({ relayHost: 'localhost:8787', secure: false, name: 'work', engineId: b64url(pub), pending: 'AbC-_123' })
  expect(mesh?.mlkemPub).toEqual(mlkemPub)

  // Reject wrong part counts, empty pending, bad length, bad base64url, and invalid FIPS 203 modulus
  expect(parsePairingKey(`https://relay.example/link#2.${keysB64}.${nameB64}`)).toBeNull() // 3 parts
  expect(parsePairingKey(`https://relay.example/link#2.${keysB64}.${nameB64}.${pendingB64}.${mlkemB64}.extra`)).toBeNull() // 6 parts
  expect(parsePairingKey(`https://relay.example/link#2.${keysB64}.${nameB64}..${mlkemB64}`)).toBeNull() // empty pending
  expect(parsePairingKey(`https://relay.example/link#2.${keysB64}.${nameB64}.${b64url(mlkemPub.subarray(0, 1183))}`)).toBeNull()
  expect(parsePairingKey(`https://relay.example/link#2.${keysB64}.${nameB64}.not/base64url`)).toBeNull()
  const badMod = new Uint8Array(1184).fill(0xff)
  expect(parsePairingKey(`https://relay.example/link#2.${keysB64}.${nameB64}.${b64url(badMod)}`)).toBeNull()
})

/** Noise IK / IKpsk2 v1 responder: `msg1 → { payload, rs, reply(payload) → { msg2, send, recv } }`. */
async function respond(s: Identity, engineId: string, msg1: Uint8Array<ArrayBuffer>, psk?: Uint8Array<ArrayBuffer>) {
  const ss = await SymmetricState.init(psk ? 'Noise_IKpsk2_25519_AESGCM_SHA256' : 'Noise_IK_25519_AESGCM_SHA256')
  await ss.mixHash(prologue(engineId))
  await ss.mixHash(s.pub)
  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  if (psk) await ss.mixKey(re)
  await ss.mixKey(await dh(s.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 80))
  await ss.mixKey(await dh(s.priv, rs))
  const payload = await ss.decryptAndHash(msg1.subarray(80))
  return {
    payload,
    rs,
    async reply(p: Uint8Array<ArrayBuffer>) {
      const e = await generateIdentity()
      await ss.mixHash(e.pub)
      if (psk) await ss.mixKey(e.pub)
      await ss.mixKey(await dh(e.priv, re))
      await ss.mixKey(await dh(e.priv, rs))
      if (psk) await ss.mixKeyAndHash(psk)
      const msg2 = concat(e.pub, await ss.encryptAndHash(p))
      const [c1, c2] = await ss.split()
      return { msg2, send: c2, recv: c1 }
    },
  }
}

/** `theuth-link-2` `Noise_IKpsk2_25519_AESGCM_SHA256` responder (241 §3.3 A/B). */
async function respondV2(s: Identity, msg1: Uint8Array<ArrayBuffer>, pairingPsk: Uint8Array<ArrayBuffer> | null) {
  const ss = await SymmetricState.init('Noise_IKpsk2_25519_AESGCM_SHA256')
  await ss.mixHash(await prologueV2(s.pub, s.mlkemPub))
  await ss.mixHash(s.pub)
  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(re)
  await ss.mixKey(await dh(s.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 80))
  await ss.mixKey(await dh(s.priv, rs))
  const payload1 = await ss.decryptAndHash(msg1.subarray(80))
  const kind = payload1[0]
  if (kind !== LINK2_KIND_SESSION && kind !== LINK2_KIND_PAIR) throw new Error('bad kind')
  if (payload1.length < 1 + MLKEM768_CT_LEN) throw new Error('short v2 payload')
  const ct = payload1.subarray(1, 1 + MLKEM768_CT_LEN)
  const tail = payload1.subarray(1 + MLKEM768_CT_LEN)
  const mlkemSs = new Uint8Array(ml_kem768.decapsulate(ct, s.mlkemSecret))
  const pairing = kind === LINK2_KIND_PAIR
  if (pairing && !pairingPsk) return null
  const psk = pairing
    ? await hkdfSha256(LINK2_SALT, concat(pairingPsk!, mlkemSs), LINK2_INFO_PAIR)
    : await hkdfSha256(LINK2_SALT, mlkemSs, LINK2_INFO_SESSION)
  return {
    pairing,
    payload: tail,
    rs,
    async reply(p: Uint8Array<ArrayBuffer>) {
      const e = await generateIdentity()
      await ss.mixHash(e.pub)
      await ss.mixKey(e.pub)
      await ss.mixKey(await dh(e.priv, re))
      await ss.mixKey(await dh(e.priv, rs))
      await ss.mixKeyAndHash(psk)
      const msg2 = concat(e.pub, await ss.encryptAndHash(p))
      const [c1, c2] = await ss.split()
      return { msg2, send: c2, recv: c1 }
    },
  }
}

/** `theuth-link-3` `Noise_IKpsk2_25519_AESGCM_SHA256` responder (241 §3). */
async function respondV3(s: Identity, msg1: Uint8Array<ArrayBuffer>, pairingPsk: Uint8Array<ArrayBuffer> | null) {
  const ss = await SymmetricState.init('Noise_IKpsk2_25519_AESGCM_SHA256')
  await ss.mixHash(await prologueV3(s.pub, s.mlkemPub, s.mldsaPub))
  await ss.mixHash(s.pub)
  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(re)
  await ss.mixKey(await dh(s.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 80))
  await ss.mixKey(await dh(s.priv, rs))
  const payload1 = await ss.decryptAndHash(msg1.subarray(80))
  const kind = payload1[0]
  if (kind !== LINK3_KIND_SESSION && kind !== LINK3_KIND_PAIR) throw new Error('bad kind')
  if (payload1.length < 1 + MLKEM768_CT_LEN) throw new Error('short v3 payload')
  const ct = payload1.subarray(1, 1 + MLKEM768_CT_LEN)
  const tail = payload1.subarray(1 + MLKEM768_CT_LEN)
  const mlkemSs = new Uint8Array(ml_kem768.decapsulate(ct, s.mlkemSecret))
  const pairing = kind === LINK3_KIND_PAIR
  if (pairing && !pairingPsk) return null
  const psk = pairing
    ? await hkdfSha256(LINK3_SALT, concat(pairingPsk!, mlkemSs), LINK3_INFO_PAIR)
    : await hkdfSha256(LINK3_SALT, mlkemSs, LINK3_INFO_SESSION)
  return {
    pairing,
    payload: tail,
    rs,
    async reply(p: Uint8Array<ArrayBuffer>) {
      const e = await generateIdentity()
      await ss.mixHash(e.pub)
      await ss.mixKey(e.pub)
      await ss.mixKey(await dh(e.priv, re))
      await ss.mixKey(await dh(e.priv, rs))
      await ss.mixKeyAndHash(psk)
      const msg2 = concat(e.pub, await ss.encryptAndHash(p))
      const handshakeHash = ss.h
      const [c1, c2] = await ss.split()
      return { msg2, handshakeHash, send: c2, recv: c1 }
    },
  }
}

type Conn = {
  keys?: { send: CipherState; recv: CipherState }
  asm: Reassembler
  subs: number
  enrol?: string
  v3Pending?: {
    handshakeHash: Uint8Array<ArrayBuffer>
    deviceId: string
    expectedMldsaPub?: Uint8Array<ArrayBuffer>
    pairing: boolean
  }
}

/** One engine behind one relay, driving fake device sockets. */
class FakeEngine {
  static: Promise<Identity> = generateIdentity()
  id = ''
  mlkemPubB64 = ''
  mldsaPubB64 = ''
  mldsaHashB64 = ''
  psk: Uint8Array<ArrayBuffer> | null = null
  enrolled: string[] = []
  enrolledMldsa = new Map<string, Uint8Array<ArrayBuffer>>()
  online = true
  /** `false`: the relay refuses TCP; every new socket closes without opening. */
  reachable = true
  /** `true`: accepts v2 `IKpsk2` handshakes (241 §3.4). */
  v2Enabled = true
  /** `true`: accepts v3 `IKpsk2` + ML-DSA-65 handshakes (241 §3). */
  v3Enabled = true
  /** Test seam to tamper with `EngineAuth` sent by responder (e.g. flip sig bit or wrong flags). */
  corruptEngineAuth: 'none' | 'flip-sig' | 'wrong-flags' | 'wrong-pk' = 'none'
  /** When set, included as `mlkem_pub` on link-1 `SessionHello` (opportunistic upgrade). */
  advertiseMlkemOnV1: string | undefined = undefined
  /** When set, included as `mldsa_pub` on link-1 or link-2 `SessionHello` (opportunistic upgrade). */
  advertiseMldsaOnV1OrV2: string | undefined = undefined
  handshakes: Array<{ version: 1 | 2 | 3; pairing: boolean; msg1Len: number }> = []
  seenMsg1Lengths: number[] = []
  lastPairHello: Record<string, unknown> | null = null
  deviceAuths: Array<{ deviceId: string; tofu: boolean }> = []
  dataFramesAfterMsg2 = 0
  attempts = 0
  sockets = new Set<FakeSocket>()
  requests: string[] = []
  #conns = new Map<FakeSocket, Conn>()

  async ready() {
    const s = await this.static
    this.id = b64url(s.pub)
    this.mlkemPubB64 = b64url(s.mlkemPub)
    this.mldsaPubB64 = b64url(s.mldsaPub)
    this.mldsaHashB64 = b64url(await sha256(s.mldsaPub))
    return this
  }

  attach(ws: FakeSocket) {
    this.sockets.add(ws)
    this.#conns.set(ws, { asm: new Reassembler(), subs: 0 })
    ws.deliver(Uint8Array.of(OP_PRESENCE, this.online ? 1 : 0))
  }

  setOnline(online: boolean) {
    this.online = online
    for (const ws of this.sockets) {
      this.#conns.set(ws, { asm: new Reassembler(), subs: 0 })
      ws.deliver(Uint8Array.of(OP_PRESENCE, online ? 1 : 0))
    }
  }

  async fromDevice(ws: FakeSocket, bytes: Uint8Array<ArrayBuffer>) {
    const f = decodeFrame(bytes)
    if (f?.op !== 'data' || !this.online) return
    const conn = this.#conns.get(ws)!
    const s = await this.static
    if (!conn.keys) {
      this.seenMsg1Lengths.push(f.payload.length)
      let version: 1 | 2 | 3 = 1
      let pairing = false
      let r: {
        payload: Uint8Array<ArrayBuffer>
        rs: Uint8Array<ArrayBuffer>
        reply(
          p: Uint8Array<ArrayBuffer>,
        ): Promise<{ msg2: Uint8Array<ArrayBuffer>; handshakeHash?: Uint8Array<ArrayBuffer>; send: CipherState; recv: CipherState }>
      } | null = null
      if (this.v3Enabled && f.payload.length >= 1185) {
        const v3 = await respondV3(s, f.payload, this.psk).catch(() => null)
        if (v3) {
          r = v3
          pairing = v3.pairing
          version = 3
        }
      }
      if (!r && this.v2Enabled && f.payload.length >= 1185) {
        const v2 = await respondV2(s, f.payload, this.psk).catch(() => null)
        if (v2) {
          r = v2
          pairing = v2.pairing
          version = 2
        }
      }
      if (!r) {
        r = await respond(s, this.id, f.payload).catch(() => null)
        if (!r && this.psk) {
          r = await respond(s, this.id, f.payload, this.psk).catch(() => null)
          pairing = true
        }
      }
      if (!r || (!pairing && !this.enrolled.includes(b64url(r.rs)))) {
        ws.deliver(Uint8Array.of(0x03, 3))
        ws.close()
        return
      }
      this.handshakes.push({ version, pairing, msg1Len: f.payload.length })
      const devId = b64url(r.rs)
      let pairMldsaPub: Uint8Array<ArrayBuffer> | undefined
      if (pairing) {
        const hello = JSON.parse(text.decode(r.payload)) as Record<string, unknown>
        this.lastPairHello = hello
        expect(hello.name).toBe('Test phone')
        expect(hello.platform).toBe('web')
        expect(typeof hello.mlkem_pub).toBe('string')
        const decodedMlkem = unb64url(hello.mlkem_pub as string)
        expect(decodedMlkem && isValidMlkemPub(decodedMlkem)).toBe(true)
        if (typeof hello.mldsa_pub === 'string') {
          const decodedMldsa = unb64url(hello.mldsa_pub)
          if (decodedMldsa && isValidMldsaPub(decodedMldsa)) pairMldsaPub = decodedMldsa
        }
        if (version === 3 && !pairMldsaPub) {
          ws.deliver(Uint8Array.of(0x03, 3))
          ws.close()
          return
        }
        conn.enrol = devId
      } else expect(r.payload).toEqual(EMPTY)
      const knownMldsa = this.enrolledMldsa.get(devId)
      const sessionHello: Record<string, unknown> = { name: 'Fake engine', version: '0.0' }
      if (version === 1 && this.advertiseMlkemOnV1 !== undefined) sessionHello.mlkem_pub = this.advertiseMlkemOnV1
      if (version !== 3 && this.advertiseMldsaOnV1OrV2 !== undefined) sessionHello.mldsa_pub = this.advertiseMldsaOnV1OrV2
      if (version === 3 && !pairing && !knownMldsa) sessionHello.need_mldsa_pub = true
      const { msg2, handshakeHash, send, recv } = await r.reply(utf8.encode(JSON.stringify(pairing ? { name: 'Fake engine' } : sessionHello)))
      conn.keys = { send, recv }
      ws.deliver(encodeData(msg2))
      if (version === 3) {
        const h = handshakeHash!
        let authPt: Uint8Array<ArrayBuffer>
        if (this.corruptEngineAuth === 'wrong-pk') {
          const other = mldsaKeypairFromSeed(new Uint8Array(32).fill(0xfe))
          authPt = buildEngineAuth(h, other.mldsaSecret, { pk: pairing ? other.mldsaPub : undefined })
        } else if (this.corruptEngineAuth === 'wrong-flags') {
          authPt = buildEngineAuth(h, s.mldsaSecret, { pk: pairing ? undefined : s.mldsaPub })
        } else {
          authPt = buildEngineAuth(h, s.mldsaSecret, { pk: pairing ? s.mldsaPub : undefined })
          if (this.corruptEngineAuth === 'flip-sig') authPt[authPt.length - 1]! ^= 0x01
        }
        ws.deliver(encodeData(await send.encrypt(EMPTY, authPt)))
        conn.v3Pending = {
          handshakeHash: h,
          deviceId: devId,
          expectedMldsaPub: pairing ? pairMldsaPub : knownMldsa,
          pairing,
        }
      }
      return
    }
    this.dataFramesAfterMsg2++
    const pt = await conn.keys.recv.decrypt(EMPTY, f.payload)
    if (conn.v3Pending) {
      const p = conn.v3Pending
      conn.v3Pending = undefined
      try {
        const verifiedPk = verifyDeviceAuth(
          pt,
          p.handshakeHash,
          p.expectedMldsaPub ? { mode: 'pinned', pinnedMldsaPub: p.expectedMldsaPub } : { mode: 'tofu' },
        )
        this.deviceAuths.push({ deviceId: p.deviceId, tofu: !p.expectedMldsaPub })
        this.enrolledMldsa.set(p.deviceId, verifiedPk)
        if (conn.enrol) {
          this.enrolled.push(conn.enrol)
          this.psk = null
          conn.enrol = undefined
        }
      } catch {
        ws.deliver(Uint8Array.of(0x03, 3))
        ws.close()
      }
      return
    }
    const whole = conn.asm.push(pt)
    // Like the real engine: the device row is written (and the secret consumed) only once a transport record decrypts.
    if (conn.enrol) {
      this.enrolled.push(conn.enrol)
      this.psk = null
    }
    conn.enrol = undefined
    if (!whole) return
    const req = JSON.parse(text.decode(whole)) as { id: number; method: string; params: unknown[] }
    this.requests.push(req.method)
    const reply = async (msg: unknown) => {
      for (const rec of splitRecords(utf8.encode(JSON.stringify(msg)))) ws.deliver(encodeData(await conn.keys!.send.encrypt(EMPTY, rec)))
    }
    if (req.method === 'info') await reply({ jsonrpc: '2.0', id: req.id, result: { name: 'Fake engine', version: '0.0' } })
    else if (req.method === 'list_sessions') await reply({ jsonrpc: '2.0', id: req.id, result: [] })
    else if (req.method === 'echo') await reply({ jsonrpc: '2.0', id: req.id, result: req.params[0] })
    else if (req.method === 'subscribe_events') {
      const sub = ++conn.subs
      await reply({ jsonrpc: '2.0', id: req.id, result: sub })
      await reply({ jsonrpc: '2.0', method: 'subscribe_events', params: { subscription: sub, result: { type: 'Lagged', count: 1 } } })
    } else await reply({ jsonrpc: '2.0', id: req.id, error: { code: -32601, message: 'no such method' } })
  }
}

/** The subset of `WebSocket` the link code touches, wired to one `FakeEngine`. */
class FakeSocket {
  static engine: FakeEngine
  readyState = 0
  binaryType = 'blob'
  onopen: (() => void) | null = null
  onmessage: ((m: { data: ArrayBuffer }) => void) | null = null
  onclose: (() => void) | null = null
  onerror: (() => void) | null = null
  url: string
  /** Mirror `LinkTransport.#inbound`: frames must reach `FakeEngine.fromDevice` strictly in FIFO order so AES-GCM nonces and record reassembly never race. */
  #inbound: Promise<void> = Promise.resolve()

  constructor(url: string, protocols: string[]) {
    this.url = url
    expect(protocols).toEqual([...SUBPROTOCOLS])
    expect(url).toBe(`ws://relay.test/h/${FakeSocket.engine.id}`)
    FakeSocket.engine.attempts++
    queueMicrotask(() => {
      if (!FakeSocket.engine.reachable) {
        this.readyState = 3
        this.onerror?.()
        this.onclose?.()
        return
      }
      this.readyState = 1
      this.onopen?.()
      // PRESENCE arrives as its own task, after the `open` continuation ran.
      setTimeout(() => FakeSocket.engine.attach(this), 0)
    })
  }

  send(bytes: Uint8Array<ArrayBuffer>) {
    this.#inbound = this.#inbound.then(() => FakeSocket.engine.fromDevice(this, bytes))
  }

  deliver(bytes: Uint8Array<ArrayBuffer>) {
    if (this.readyState !== 1) return
    this.onmessage?.({ data: Uint8Array.from(bytes).buffer })
  }

  close() {
    if (this.readyState === 3) return
    this.readyState = 3
    FakeSocket.engine.sockets.delete(this)
    queueMicrotask(() => this.onclose?.())
  }
}

const WS = FakeSocket as unknown as typeof WebSocket
const key = (h: FakeEngine, secret: Uint8Array<ArrayBuffer>) => `http://relay.test/link#1.${b64url(concat(unb64url(h.id) as Uint8Array<ArrayBuffer>, secret))}.${b64url(utf8.encode('Fake'))}`
const until = (cond: () => boolean, timeout = 1000) => vi.waitFor(() => expect(cond()).toBe(true), { timeout })

test('pair: IKpsk2, PairAccept name, first record enrols the device; wrong secret is rejected', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  const identity = () => Promise.resolve(device)
  h.psk = crypto.getRandomValues(new Uint8Array(32))
  await expect(pair(key(h, new Uint8Array(32).fill(9)), 'Test phone', { ws: WS, identity })).rejects.toThrow('expired or used key')
  expect(h.enrolled).toEqual([])
  const engine = await pair(key(h, h.psk), 'Test phone', { ws: WS, identity })
  expect(engine).toMatchObject({ id: h.id, name: 'Fake engine', relayHost: 'relay.test', secure: false })
  expect(h.enrolled).toEqual([b64url(device.pub)])
  expect(h.requests).toEqual(['info'])
  expect(useEngines.getState().engines.map((x) => x.id)).toContain(h.id)
  expect(h.sockets.size).toBe(0)
  // the key is single use: no pending secret → the engine refuses
  await expect(pair(key(h, new Uint8Array(32)), 'Test phone', { ws: WS, identity })).rejects.toThrow('expired or used key')
})

test('session: IK over the relay, RPC round trips, large records split/reassemble, presence flips reconnect', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  const engine = { id: h.id, name: 'old name', relayHost: 'relay.test', secure: false, pairedAt: 0, lastSeen: 0, order: 0, kind: 'engine' as const }
  useEngines.getState().add(engine)
  const t = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
  const client = new RpcClient(t)
  const states: string[] = []
  client.onState((s) => states.push(s))
  const events: unknown[] = []
  void client.subscribe(null, null, (e) => events.push(e))
  await client.connect()
  expect(states).toEqual(['closed', 'connecting', 'open'])
  expect(useEngines.getState().presence[h.id]).toBe('online')
  // the local label is the user's; the live name arrives in the hello
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.name).toBe('old name')
  expect(t.hello?.name).toBe('Fake engine')
  expect(await client.call('list_sessions', [])).toEqual([])
  await until(() => events.length === 1)
  const big = 'x'.repeat(recordMax() * 2 + 7)
  expect(await client.call('echo', [big])).toBe(big)

  h.setOnline(false)
  await until(() => states.at(-1) === 'reconnecting')
  expect(useEngines.getState().presence[h.id]).toBe('offline')
  await expect(client.call('list_sessions', [])).rejects.toThrow('not connected')
  h.setOnline(true)
  await until(() => states.at(-1) === 'open')
  await until(() => events.length === 2) // re-subscribed after the new handshake
  expect(h.requests.filter((m) => m === 'subscribe_events')).toHaveLength(2)
  client.close()
  expect(states.at(-1)).toBe('closed')
  expect(h.sockets.size).toBe(0)
})

test('session: raw socket close (relay restart) → reconnecting → new socket → open', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  const engine = { id: h.id, name: 'x', relayHost: 'relay.test', secure: false, pairedAt: 0, lastSeen: 0, order: 0, kind: 'engine' as const }
  useEngines.getState().add(engine)
  const client = new RpcClient(new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) }))
  const states: string[] = []
  client.onState((s) => states.push(s))
  await client.connect()
  const first = [...h.sockets][0]!
  // TCP close, no CLOSE frame: the relay process died.
  first.readyState = 3
  h.sockets.delete(first)
  first.onclose?.()
  await until(() => states.at(-1) === 'reconnecting')
  expect(h.sockets.size).toBe(0)
  await until(() => states.at(-1) === 'open')
  expect(h.sockets.size).toBe(1)
  expect([...h.sockets][0]).not.toBe(first)
  expect(await client.call('list_sessions', [])).toEqual([])
  client.close()
})

test('session: a handshake that finishes after reset() does not resurrect the forgotten socket (95 S5)', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  const engine = { id: h.id, name: 'x', relayHost: 'relay.test', secure: false, pairedAt: 0, lastSeen: 0, order: 0, kind: 'engine' as const }
  useEngines.getState().add(engine)
  const t = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
  const states: string[] = []
  t.onState((s) => states.push(s))
  // On the first socket only: msg2 is the first DATA frame in; `#frame` starts one microtask later and
  // parks on `hs.finish`, so a reset() queued behind it lands mid-await.
  const attach = h.attach.bind(h)
  let armed = true
  h.attach = (ws) => {
    attach(ws)
    const onmessage = ws.onmessage!
    ws.onmessage = (m) => {
      onmessage(m)
      if (armed && decodeFrame(new Uint8Array(m.data))?.op === 'data') {
        armed = false
        queueMicrotask(() => t.reset())
      }
    }
  }
  await expect(t.connect()).rejects.toThrow('socket closed')
  expect(states).toEqual(['connecting', 'reconnecting'])
  // An unguarded continuation would install the stale session and resolve this connect() early; the round trip
  // then fails (stale keys on the new socket, or the send dropped when the real PRESENCE 1 drops that session).
  const replies: string[] = []
  t.onMessage((m) => replies.push(m))
  await t.connect()
  t.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'info', params: [] }))
  await until(() => replies.length === 1)
  expect(h.attempts).toBe(2)
  expect(states).toEqual(['connecting', 'reconnecting', 'connecting', 'open'])
  t.close()
})

test('session: relay refuses two upgrades, then accepts → open; served from the relay origin the cookie is refetched first', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  const engine = { id: h.id, name: 'x', relayHost: 'relay.test', secure: false, pairedAt: 0, lastSeen: 0, order: 0, kind: 'engine' as const }
  useEngines.getState().add(engine)
  // The web build: page origin = relay; a relay restart rotates the `__Host-link` secret → every upgrade is 403 until a page fetch.
  vi.stubGlobal('location', { host: 'relay.test' })
  const fetchMock = vi.fn(() => Promise.resolve(new Response('')))
  vi.stubGlobal('fetch', fetchMock)
  try {
    h.reachable = false
    const client = new RpcClient(new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) }))
    const states: string[] = []
    client.onState((s) => states.push(s))
    await expect(client.connect()).rejects.toThrow('socket closed')
    expect(fetchMock).not.toHaveBeenCalled() // first attempt: nothing was refused yet
    await until(() => h.attempts >= 2, 5_000)
    expect(fetchMock).toHaveBeenCalledWith('/', { cache: 'no-store' })
    h.reachable = true
    await until(() => states.at(-1) === 'open', 5_000)
    expect(await client.call('list_sessions', [])).toEqual([])
    client.close()
  } finally {
    vi.unstubAllGlobals()
  }
})

// ---- theuth-link-2 (design 241) ----

const keyV2 = (h: FakeEngine, secret: Uint8Array<ArrayBuffer>, pending?: string) => {
  const base = `http://relay.test/link#2.${b64url(concat(unb64url(h.id) as Uint8Array<ArrayBuffer>, secret))}.${b64url(utf8.encode('Fake'))}`
  return pending ? `${base}.${b64url(utf8.encode(pending))}.${h.mlkemPubB64}` : `${base}.${h.mlkemPubB64}`
}

test('v2 pair: #2. pairing string runs hybrid IKpsk2, sends mlkem_pub, persists engine.mlkemPub, rejects wrong secret', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  const identity = () => Promise.resolve(device)
  h.psk = crypto.getRandomValues(new Uint8Array(32))

  // Wrong pairing secret → rejected, not enrolled
  await expect(pair(keyV2(h, new Uint8Array(32).fill(9)), 'Test phone', { ws: WS, identity })).rejects.toThrow('expired or used key')
  expect(h.enrolled).toEqual([])

  // Valid 5-part mesh v2 pairing
  const engine = await pair(keyV2(h, h.psk, 'pend-42'), 'Test phone', { ws: WS, identity })
  expect(engine).toMatchObject({ id: h.id, name: 'Fake engine', kind: 'mesh', meshName: 'Fake', mlkemPub: h.mlkemPubB64 })
  expect(h.enrolled).toEqual([b64url(device.pub)])
  expect(h.handshakes.at(-1)).toMatchObject({ version: 2, pairing: true })
  expect(h.lastPairHello).toMatchObject({ name: 'Test phone', platform: 'web', pending: 'pend-42', mlkem_pub: b64url(device.mlkemPub) })
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mlkemPub).toBe(h.mlkemPubB64)
})

test('v2 session: pinned engine.mlkemPub uses hybrid IKpsk2 and completes RPC round trip', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  const engine = {
    id: h.id,
    name: 'PQ Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
  }
  useEngines.getState().add(engine)
  const client = new RpcClient(new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) }))
  await client.connect()
  expect(h.handshakes).toHaveLength(1)
  expect(h.handshakes[0]).toEqual({ version: 2, pairing: false, msg1Len: 1185 })
  expect(await client.call('list_sessions', [])).toEqual([])
  client.close()
})

test('opportunistic upgrade: link-1 SessionHello with valid mlkem_pub persists it so next connect uses link-2', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  h.advertiseMlkemOnV1 = h.mlkemPubB64
  const engine = { id: h.id, name: 'Legacy Mac', relayHost: 'relay.test', secure: false, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine' as const }
  useEngines.getState().add(engine)
  const t = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
  const client = new RpcClient(t)
  const states: string[] = []
  client.onState((s) => states.push(s))
  await client.connect()

  // First connect used link-1 and persisted the advertised mlkem_pub.
  expect(h.handshakes).toHaveLength(1)
  expect(h.handshakes[0]).toMatchObject({ version: 1, pairing: false })
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mlkemPub).toBe(h.mlkemPubB64)

  // Reconnect (presence flip) on the SAME transport automatically upgrades to link-2!
  h.setOnline(false)
  await until(() => states.at(-1) === 'reconnecting')
  h.setOnline(true)
  await until(() => states.at(-1) === 'open')
  expect(h.handshakes).toHaveLength(2)
  expect(h.handshakes[1]).toEqual({ version: 2, pairing: false, msg1Len: 1185 })
  expect(await client.call('list_sessions', [])).toEqual([])
  client.close()
})

test('opportunistic upgrade ignores invalid mlkem_pub in link-1 SessionHello', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  h.advertiseMlkemOnV1 = b64url(new Uint8Array(1184).fill(0xff)) // invalid FIPS 203 modulus
  const engine = { id: h.id, name: 'Bad Adv', relayHost: 'relay.test', secure: false, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine' as const }
  useEngines.getState().add(engine)
  const client = new RpcClient(new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) }))
  await client.connect()
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mlkemPub).toBeUndefined()
  client.close()
})

test('no-downgrade: pinned engine.mlkemPub never falls back to link-1 when peer rejects v2 or stored key is corrupt', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  h.v2Enabled = false // v1-only engine
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))

  // 1. Pinned valid mlkemPub against a v1-only engine: v2 msg1 is refused; NEVER falls back to link-1.
  const pinned = {
    id: h.id,
    name: 'Pinned Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
  }
  useEngines.getState().add(pinned)
  const closedReasons: number[] = []
  const t1 = new LinkTransport(pinned, {
    ws: WS,
    identity: () => Promise.resolve(device),
    onClose: (r) => closedReasons.push(r),
  })
  await expect(t1.connect()).rejects.toThrow()
  expect(h.seenMsg1Lengths).toEqual([1185])
  expect(h.handshakes).toEqual([]) // link-1 handshake was never sent or completed
  expect(closedReasons).toEqual([3])
  expect(useEngines.getState().link[h.id]).toMatchObject({ phase: 'lost', sticky: 'revoked' })
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mlkemPub).toBe(h.mlkemPubB64)
  t1.close()

  // 2. Corrupted stored mlkemPub: throws immediately and sends ZERO link-1 frames.
  h.seenMsg1Lengths = []
  const corrupt = { ...pinned, mlkemPub: 'not-a-valid-mlkem-key' }
  useEngines.getState().add(corrupt)
  const t2 = new LinkTransport(corrupt, { ws: WS, identity: () => Promise.resolve(device) })
  await expect(t2.connect()).rejects.toThrow('invalid stored ML-KEM public key')
  expect(h.seenMsg1Lengths).toEqual([])
  t2.close()
})

// ---- theuth-link-3 (design 241: ML-DSA-65 hybrid authentication) ----

const keyV3 = (h: FakeEngine, secret: Uint8Array<ArrayBuffer>, pending?: string) => {
  const base = `http://relay.test/link#3.${b64url(concat(unb64url(h.id) as Uint8Array<ArrayBuffer>, secret))}.${b64url(utf8.encode('Fake'))}`
  return pending
    ? `${base}.${b64url(utf8.encode(pending))}.${h.mlkemPubB64}.${h.mldsaHashB64}`
    : `${base}.${h.mlkemPubB64}.${h.mldsaHashB64}`
}

test('SUBPROTOCOLS offers theuth-link-3, theuth-link-2, theuth-link-1 in order', () => {
  expect([...SUBPROTOCOLS]).toEqual(['theuth-link-3', 'theuth-link-2', 'theuth-link-1'])
})

test('parsePairingKey: #3. pairing strings (5-part engine, 6-part mesh, and bare 3.<…>) validate mlkem_pub and 32-byte mldsa_hash', async () => {
  const pub = new Uint8Array(32).fill(1)
  const secret = new Uint8Array(32).fill(2)
  const { mlkemPub } = mlkemKeypairFromSeed(new Uint8Array(64).fill(5))
  const { mldsaPub } = mldsaKeypairFromSeed(new Uint8Array(32).fill(6))
  const mldsaHash = await sha256(mldsaPub)
  const mlkemB64 = b64url(mlkemPub)
  const hashB64 = b64url(mldsaHash)
  const keysB64 = b64url(concat(pub, secret))
  const nameB64 = b64url(utf8.encode('Studio Mac'))
  const pendingB64 = b64url(utf8.encode('AbC-_123'))

  // 5 parts = v3 engine pairing
  const eng = parsePairingKey(`https://relay.example.com:8787/link#3.${keysB64}.${nameB64}.${mlkemB64}.${hashB64}`)
  expect(eng).toMatchObject({ relayHost: 'relay.example.com:8787', secure: true, name: 'Studio Mac', engineId: b64url(pub) })
  expect(eng?.pending).toBeUndefined()
  expect(eng?.mlkemPub).toEqual(mlkemPub)
  expect(eng?.mldsaHash).toEqual(mldsaHash)

  // 6 parts = v3 mesh pairing
  const mesh = parsePairingKey(`http://localhost:8787/link#3.${keysB64}.d29yaw.${pendingB64}.${mlkemB64}.${hashB64}`)
  expect(mesh).toMatchObject({ relayHost: 'localhost:8787', secure: false, name: 'work', engineId: b64url(pub), pending: 'AbC-_123' })
  expect(mesh?.mlkemPub).toEqual(mlkemPub)
  expect(mesh?.mldsaHash).toEqual(mldsaHash)

  // Bare `3.<…>` works when location is present
  vi.stubGlobal('location', { host: 'relay.local', protocol: 'https:' })
  try {
    const bare = parsePairingKey(`3.${keysB64}.${nameB64}.${mlkemB64}.${hashB64}`)
    expect(bare).toMatchObject({ relayHost: 'relay.local', secure: true, name: 'Studio Mac', engineId: b64url(pub) })
    expect(bare?.mldsaHash).toEqual(mldsaHash)
  } finally {
    vi.unstubAllGlobals()
  }

  // Reject wrong part counts, empty pending, bad mlkem, bad hash length, bad base64url
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}.${mlkemB64}`)).toBeNull() // 4 parts
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}.${pendingB64}.${mlkemB64}.${hashB64}.extra`)).toBeNull() // 7 parts
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}..${mlkemB64}.${hashB64}`)).toBeNull() // empty pending
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}.${mlkemB64}.${b64url(mldsaHash.subarray(0, 31))}`)).toBeNull()
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}.${mlkemB64}.${b64url(concat(mldsaHash, Uint8Array.of(0)))}`)).toBeNull()
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}.${mlkemB64}.not/base64url`)).toBeNull()
  const badMod = new Uint8Array(1184).fill(0xff)
  expect(parsePairingKey(`https://relay.example/link#3.${keysB64}.${nameB64}.${b64url(badMod)}.${hashB64}`)).toBeNull()
})

test('v3 pair: #3. pairing verifies EngineAuth before DeviceAuth, pipelines info at nonce 1, persists mlkemPub + mldsaPub', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  const identity = () => Promise.resolve(device)
  h.psk = crypto.getRandomValues(new Uint8Array(32))

  // 1. Bad EngineAuth signature → rejects and sends ZERO transport frames (no DeviceAuth, no info)
  h.corruptEngineAuth = 'flip-sig'
  await expect(pair(keyV3(h, h.psk), 'Test phone', { ws: WS, identity })).rejects.toThrow(/signature invalid/)
  expect(h.dataFramesAfterMsg2).toBe(0)
  expect(h.enrolled).toEqual([])

  // 2. Wrong engine ML-DSA key (hash mismatch) → rejects before sending anything
  h.corruptEngineAuth = 'wrong-pk'
  await expect(pair(keyV3(h, h.psk), 'Test phone', { ws: WS, identity })).rejects.toThrow(/hash mismatch/)
  expect(h.dataFramesAfterMsg2).toBe(0)
  expect(h.enrolled).toEqual([])

  // 3. Valid 6-part mesh v3 pairing
  h.corruptEngineAuth = 'none'
  const engine = await pair(keyV3(h, h.psk, 'pend-v3'), 'Test phone', { ws: WS, identity })
  expect(engine).toMatchObject({
    id: h.id,
    name: 'Fake engine',
    kind: 'mesh',
    meshName: 'Fake',
    mlkemPub: h.mlkemPubB64,
    mldsaPub: h.mldsaPubB64,
  })
  expect(h.enrolled).toEqual([b64url(device.pub)])
  expect(h.handshakes.at(-1)).toMatchObject({ version: 3, pairing: true })
  expect(h.lastPairHello).toMatchObject({
    name: 'Test phone',
    platform: 'web',
    pending: 'pend-v3',
    mlkem_pub: b64url(device.mlkemPub),
    mldsa_pub: b64url(device.mldsaPub),
  })
  expect(h.deviceAuths).toEqual([{ deviceId: b64url(device.pub), tofu: false }])
  expect(h.requests).toEqual(['info'])
  const persisted = useEngines.getState().engines.find((x) => x.id === h.id)
  expect(persisted?.mlkemPub).toBe(h.mlkemPubB64)
  expect(persisted?.mldsaPub).toBe(h.mldsaPubB64)
})

test('v3 session: pinned mldsaPub verifies EngineAuth before open, sends DeviceAuth (pinned & TOFU), pipelines RPC at nonce 1', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  const devId = b64url(device.pub)
  h.enrolled.push(devId)
  // First connect: engine does not yet have device's mldsa_pub → sets need_mldsa_pub: true (TOFU upgrade)
  const engine = {
    id: h.id,
    name: 'PQ3 Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
    mldsaPub: h.mldsaPubB64,
  }
  useEngines.getState().add(engine)
  const t = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
  const client = new RpcClient(t)
  const states: string[] = []
  client.onState((s) => states.push(s))
  await client.connect()
  expect(h.handshakes).toHaveLength(1)
  expect(h.handshakes[0]).toEqual({ version: 3, pairing: false, msg1Len: 1185 })
  expect(h.deviceAuths).toEqual([{ deviceId: devId, tofu: true }])
  expect(h.enrolledMldsa.get(devId)).toEqual(device.mldsaPub)
  expect(await client.call('list_sessions', [])).toEqual([])

  // Second connect (presence flip): engine now has device's mldsa_pub → pinned DeviceAuth (flags=0x00)
  h.setOnline(false)
  await until(() => states.at(-1) === 'reconnecting')
  h.setOnline(true)
  await until(() => states.at(-1) === 'open')
  expect(h.handshakes).toHaveLength(2)
  expect(h.handshakes[1]).toEqual({ version: 3, pairing: false, msg1Len: 1185 })
  expect(h.deviceAuths).toEqual([
    { deviceId: devId, tofu: true },
    { deviceId: devId, tofu: false },
  ])
  expect(await client.call('list_sessions', [])).toEqual([])
  client.close()
})

test('v3 session: bad EngineAuth aborts before emitting open and sends ZERO DeviceAuth or app bytes', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  h.enrolledMldsa.set(b64url(device.pub), device.mldsaPub)
  const engine = {
    id: h.id,
    name: 'Tampered Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
    mldsaPub: h.mldsaPubB64,
  }
  useEngines.getState().add(engine)

  for (const mode of ['flip-sig', 'wrong-flags'] as const) {
    h.corruptEngineAuth = mode
    h.dataFramesAfterMsg2 = 0
    const t = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
    const states: string[] = []
    t.onState((s) => states.push(s))
    await expect(t.connect()).rejects.toThrow()
    expect(states).not.toContain('open')
    expect(h.dataFramesAfterMsg2).toBe(0)
    t.close()
  }
})

test('opportunistic upgrade: link-2 SessionHello with mldsa_pub upgrades next connect to link-3 without overwriting pinned keys', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))
  h.advertiseMldsaOnV1OrV2 = h.mldsaPubB64
  const engine = {
    id: h.id,
    name: 'V2 Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
  }
  useEngines.getState().add(engine)
  const t = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
  const client = new RpcClient(t)
  const states: string[] = []
  client.onState((s) => states.push(s))
  await client.connect()

  // First connect ran link-2 and persisted mldsaPub.
  expect(h.handshakes).toHaveLength(1)
  expect(h.handshakes[0]).toEqual({ version: 2, pairing: false, msg1Len: 1185 })
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mldsaPub).toBe(h.mldsaPubB64)

  // Reconnect upgrades directly to link-3 with TOFU DeviceAuth.
  h.setOnline(false)
  await until(() => states.at(-1) === 'reconnecting')
  h.setOnline(true)
  await until(() => states.at(-1) === 'open')
  expect(h.handshakes).toHaveLength(2)
  expect(h.handshakes[1]).toEqual({ version: 3, pairing: false, msg1Len: 1185 })
  expect(h.deviceAuths).toEqual([{ deviceId: b64url(device.pub), tofu: true }])
  expect(await client.call('list_sessions', [])).toEqual([])
  client.close()
})

test('opportunistic upgrade: link-1 SessionHello with mlkem_pub + mldsa_pub jumps to link-3; invalid mldsa_pub ignored', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))

  // Invalid mldsa_pub length is ignored while valid mlkem_pub is still pinned.
  h.advertiseMlkemOnV1 = h.mlkemPubB64
  h.advertiseMldsaOnV1OrV2 = b64url(new Uint8Array(100))
  const e1 = { id: h.id, name: 'Bad Dsa', relayHost: 'relay.test', secure: false, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine' as const }
  useEngines.getState().add(e1)
  const c1 = new RpcClient(new LinkTransport(e1, { ws: WS, identity: () => Promise.resolve(device) }))
  await c1.connect()
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mlkemPub).toBe(h.mlkemPubB64)
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mldsaPub).toBeUndefined()
  c1.close()

  // Fresh engine row receiving both valid mlkem_pub and mldsa_pub jumps straight to link-3 on reconnect.
  h.handshakes = []
  h.advertiseMldsaOnV1OrV2 = h.mldsaPubB64
  const e2 = { id: h.id, name: 'V1 Mac', relayHost: 'relay.test', secure: false, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine' as const }
  useEngines.getState().add(e2)
  const t2 = new LinkTransport(e2, { ws: WS, identity: () => Promise.resolve(device) })
  const c2 = new RpcClient(t2)
  const states: string[] = []
  c2.onState((s) => states.push(s))
  await c2.connect()
  expect(h.handshakes[0]).toMatchObject({ version: 1 })
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mldsaPub).toBe(h.mldsaPubB64)

  h.setOnline(false)
  await until(() => states.at(-1) === 'reconnecting')
  h.setOnline(true)
  await until(() => states.at(-1) === 'open')
  expect(h.handshakes[1]).toEqual({ version: 3, pairing: false, msg1Len: 1185 })
  c2.close()
})

test('no-downgrade: pinned engine.mldsaPub never falls back to link-2 or link-1 on refusal, corrupt key, or missing mlkemPub', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  h.v3Enabled = false // v2/v1-only engine
  const device = await generateIdentity()
  h.enrolled.push(b64url(device.pub))

  const pinned = {
    id: h.id,
    name: 'Pinned V3 Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
    mldsaPub: h.mldsaPubB64,
  }
  useEngines.getState().add(pinned)
  const closedReasons: number[] = []
  const t1 = new LinkTransport(pinned, {
    ws: WS,
    identity: () => Promise.resolve(device),
    onClose: (r) => closedReasons.push(r),
  })
  await expect(t1.connect()).rejects.toThrow()
  expect(h.seenMsg1Lengths).toEqual([1185])
  expect(h.handshakes).toEqual([]) // neither link-2 nor link-1 was sent or completed
  expect(closedReasons).toEqual([3])
  expect(useEngines.getState().engines.find((x) => x.id === h.id)?.mldsaPub).toBe(h.mldsaPubB64)
  t1.close()

  // Corrupted stored mldsaPub: throws immediately and sends ZERO frames.
  h.seenMsg1Lengths = []
  const corruptDsa = { ...pinned, mldsaPub: 'bad-mldsa-key' }
  useEngines.getState().add(corruptDsa)
  const t2 = new LinkTransport(corruptDsa, { ws: WS, identity: () => Promise.resolve(device) })
  await expect(t2.connect()).rejects.toThrow('invalid stored ML-DSA public key')
  expect(h.seenMsg1Lengths).toEqual([])
  t2.close()

  // Pinned mldsaPub without mlkemPub: fails closed and sends ZERO frames.
  const missingKem = { ...pinned, mlkemPub: undefined }
  useEngines.getState().add(missingKem)
  const t3 = new LinkTransport(missingKem, { ws: WS, identity: () => Promise.resolve(device) })
  await expect(t3.connect()).rejects.toThrow('missing stored ML-KEM public key')
  expect(h.seenMsg1Lengths).toEqual([])
  t3.close()
})

test('v3 session: CLOSE_REFUSED after DeviceAuth before first app frame marks refused without reconnect flap', async () => {
  const h = await new FakeEngine().ready()
  FakeSocket.engine = h
  const device = await generateIdentity()
  const devId = b64url(device.pub)
  h.enrolled.push(devId)
  // Engine has a DIFFERENT ML-DSA key pinned for this device, so msg1/msg2/EngineAuth succeed
  // and the engine replies CLOSE_REFUSED when DeviceAuth arrives.
  const otherDsa = mldsaKeypairFromSeed(new Uint8Array(32).fill(0xab))
  h.enrolledMldsa.set(devId, otherDsa.mldsaPub)

  const engine = {
    id: h.id,
    name: 'Refusing V3 Mac',
    relayHost: 'relay.test',
    secure: false,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine' as const,
    mlkemPub: h.mlkemPubB64,
    mldsaPub: h.mldsaPubB64,
  }
  useEngines.getState().add(engine)

  const closedReasons: number[] = []
  const t = new LinkTransport(engine, {
    ws: WS,
    identity: () => Promise.resolve(device),
    onClose: (r) => closedReasons.push(r),
  })
  const client = new RpcClient(t)
  const states: string[] = []
  client.onState((s) => states.push(s))

  await client.connect().catch(() => undefined)
  await until(() => closedReasons.includes(3))
  await until(() => states.at(-1) === 'closed')

  expect(useEngines.getState().presence[h.id]).toBe('refused')
  expect(useEngines.getState().link[h.id]).toMatchObject({ phase: 'lost', sticky: 'revoked' })
  const attemptsAfterClose = h.attempts
  // No reconnect flap: RpcClient stays closed rather than cycling open <-> reconnecting.
  await new Promise((r) => setTimeout(r, 600))
  expect(h.attempts).toBe(attemptsAfterClose)
  expect(useEngines.getState().presence[h.id]).toBe('refused')
  expect(states).not.toContain('reconnecting')
  client.close()

  // Once the engine accepts DeviceAuth and sends a decrypted app frame, `#awaitingFirstApp` clears
  // and presence flips to 'online'; a subsequent CLOSE_REFUSED is not classified as handshake refusal.
  h.enrolledMldsa.set(devId, device.mldsaPub)
  const tOk = new LinkTransport(engine, { ws: WS, identity: () => Promise.resolve(device) })
  const cOk = new RpcClient(tOk)
  await cOk.connect()
  expect(await cOk.call('list_sessions', [])).toEqual([])
  expect(useEngines.getState().presence[h.id]).toBe('online')
  expect(useEngines.getState().link[h.id]).toMatchObject({ phase: 'ready', sticky: null })
  const sock = [...h.sockets][0]!
  sock.deliver(Uint8Array.of(0x03, 3))
  await until(() => useEngines.getState().link[h.id]?.phase === 'lost')
  expect(useEngines.getState().link[h.id]?.sticky).not.toBe('revoked')
  expect(useEngines.getState().presence[h.id]).toBe('offline')
  cOk.close()
})
