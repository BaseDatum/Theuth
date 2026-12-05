// Mode-3 `LinkDesktopChannel` tests against an in-memory WebCrypto Noise IK responder and scripted relay socket:
// noVNC rawChannel contract, mode byte 3, open/ack JSON, exact ArrayBuffer delivery (no flags byte),
// synchronous send copy, server error ack, CLOSE_REFUSED (older engine), offline presence, and cookie refresh.

import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { afterEach, expect, test, vi } from 'vitest'
import { LinkDesktopChannel, UPDATE_ENGINE_REASON } from './desktop-channel'
import type { Engine } from './engines'
import { CLOSE_REFUSED, OP_CLOSE, OP_PRESENCE, Reassembler, decodeFrame, encodeData, splitRecords } from './frames'
import { type Identity, MLKEM768_CT_LEN, b64url, generateIdentity } from './keys'
import {
  type CipherState,
  LINK2_INFO_SESSION,
  LINK2_KIND_SESSION,
  LINK2_SALT,
  LINK3_INFO_SESSION,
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
  verifyDeviceAuth,
} from './noise'
import { SUBPROTOCOLS } from './pairing'

const EMPTY = new Uint8Array(0)
const utf8 = new TextEncoder()
const text = new TextDecoder()

/** Minimal Noise_IK_25519_AESGCM_SHA256 responder using the same WebCrypto primitives as `./noise`. */
async function respondIK(
  msg1: Uint8Array<ArrayBuffer>,
  responder: Identity,
  engineId: string,
  replyPayload: Uint8Array<ArrayBuffer> = utf8.encode(JSON.stringify({ name: '333', version: 'test' })),
): Promise<{
  modePayload: Uint8Array<ArrayBuffer>
  msg2: Uint8Array<ArrayBuffer>
  recv: CipherState
  send: CipherState
}> {
  const ss = await SymmetricState.init('Noise_IK_25519_AESGCM_SHA256')
  await ss.mixHash(prologue(engineId))
  await ss.mixHash(responder.pub)

  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(await dh(responder.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 32 + 48))
  await ss.mixKey(await dh(responder.priv, rs))
  const modePayload = await ss.decryptAndHash(msg1.subarray(32 + 48))

  const e = await generateIdentity()
  await ss.mixHash(e.pub)
  await ss.mixKey(await dh(e.priv, re))
  await ss.mixKey(await dh(e.priv, rs))
  const msg2 = concat(e.pub, await ss.encryptAndHash(replyPayload))
  const [c1, c2] = await ss.split()
  // Responder receives with c1 (initiator's send) and sends with c2 (initiator's recv).
  return { modePayload, msg2, recv: c1, send: c2 }
}

class ScriptedSocket {
  static last: ScriptedSocket
  static instances: ScriptedSocket[] = []
  static failFirstOpen = false
  readyState = 0
  binaryType = ''
  onopen: (() => void) | null = null
  onclose: (() => void) | null = null
  onmessage: ((m: { data: ArrayBuffer }) => void) | null = null
  onerror: (() => void) | null = null
  sent: Uint8Array<ArrayBuffer>[] = []

  constructor(readonly url: string, readonly protocols?: string[]) {
    ScriptedSocket.last = this
    ScriptedSocket.instances.push(this)
    queueMicrotask(() => {
      if (ScriptedSocket.failFirstOpen) {
        ScriptedSocket.failFirstOpen = false
        this.readyState = 3
        this.onclose?.()
        return
      }
      this.readyState = 1
      this.onopen?.()
    })
  }

  send(data: Uint8Array<ArrayBuffer>) {
    this.sent.push(new Uint8Array(data))
  }

  deliver(bytes: Uint8Array<ArrayBuffer>) {
    const ab = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)
    this.onmessage?.({ data: ab })
  }

  close() {
    if (this.readyState === 3) return
    this.readyState = 3
    queueMicrotask(() => this.onclose?.())
  }
}

async function sendEncrypted(ws: ScriptedSocket, cipher: CipherState, msg: Uint8Array<ArrayBuffer>) {
  for (const rec of splitRecords(msg)) {
    ws.deliver(encodeData(await cipher.encrypt(EMPTY, rec)))
  }
}

async function readEncrypted(ws: ScriptedSocket, index: number, cipher: CipherState): Promise<Uint8Array<ArrayBuffer>> {
  await vi.waitFor(() => expect(ws.sent.length).toBeGreaterThan(index))
  const frame = decodeFrame(ws.sent[index]!)
  expect(frame?.op).toBe('data')
  const asm = new Reassembler()
  const plain = await cipher.decrypt(EMPTY, (frame as { op: 'data'; payload: Uint8Array<ArrayBuffer> }).payload)
  const whole = asm.push(plain)
  expect(whole).not.toBeNull()
  return whole!
}

async function setup(targetEngine: string | null = 'sky-do') {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
  }
  const ch = new LinkDesktopChannel(engine, targetEngine, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  await vi.waitFor(() => expect(ws.readyState).toBe(1))
  return { ch, ws, engine, serverId }
}

afterEach(() => {
  ScriptedSocket.instances = []
  ScriptedSocket.failFirstOpen = false
  vi.unstubAllGlobals()
})

test('satisfies noVNC rawChannel property contract', async () => {
  const { ch } = await setup()
  const required = ['send', 'close', 'binaryType', 'onerror', 'onmessage', 'onopen', 'onclose', 'protocol', 'readyState']
  const props = [...Object.keys(ch), ...Object.getOwnPropertyNames(Object.getPrototypeOf(ch))]
  for (const p of required) {
    expect(props, `missing ${p}`).toContain(p)
  }
  expect(ch.readyState).toBe(0)
  expect(ch.binaryType).toBe('arraybuffer')
  expect(ch.protocol).toBe('binary')
  ch.close()
})

test('completes mode-3 handshake, opens on ok ack, and pumps binary both ways without leaking flags byte', async () => {
  const { ch, ws, engine, serverId } = await setup('sky-do-peer')
  let opened = false
  const received: Uint8Array[] = []
  ch.onopen = () => {
    opened = true
  }
  ch.onmessage = (ev) => {
    expect(ev.data).toBeInstanceOf(ArrayBuffer)
    received.push(new Uint8Array(ev.data as ArrayBuffer))
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!)
  expect(msg1Frame?.op).toBe('data')

  const resp = await respondIK(
    (msg1Frame as { op: 'data'; payload: Uint8Array<ArrayBuffer> }).payload,
    serverId,
    engine.id,
  )
  // Mode byte 3 in IK msg1 payload.
  expect(Array.from(resp.modePayload)).toEqual([3])

  ws.deliver(encodeData(resp.msg2))
  const openMsg = await readEncrypted(ws, 1, resp.recv)
  expect(JSON.parse(text.decode(openMsg))).toEqual({ engine: 'sky-do-peer' })
  expect(opened).toBe(false)
  expect(ch.readyState).toBe(0)

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true })))
  await vi.waitFor(() => expect(opened).toBe(true))
  expect(ch.readyState).toBe(1)

  // Server → client binary frame: exact bytes, no leading FIN flags byte.
  const rfbBanner = utf8.encode('RFB 003.008\n')
  await sendEncrypted(ws, resp.send, rfbBanner)
  await vi.waitFor(() => expect(received.length).toBe(1))
  expect(received[0]).toEqual(rfbBanner)

  // Client → server: mutate source buffer immediately after send() to prove synchronous copy.
  const sharedBuf = new Uint8Array([0x52, 0x46, 0x42, 0x20, 0x30, 0x30, 0x33])
  ch.send(sharedBuf.subarray(0, 7))
  sharedBuf.fill(0xff)
  const sentToServer = await readEncrypted(ws, 2, resp.recv)
  expect(Array.from(sentToServer)).toEqual([0x52, 0x46, 0x42, 0x20, 0x30, 0x30, 0x33])

  ch.close()
})

test('server error ack triggers permanent failure and never calls onopen', async () => {
  const { ch, ws, engine, serverId } = await setup('unknown-peer')
  let opened = false
  let closed = false
  ch.onopen = () => {
    opened = true
  }
  ch.onclose = () => {
    closed = true
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const resp = await respondIK(msg1Frame.payload, serverId, engine.id)
  ws.deliver(encodeData(resp.msg2))
  await readEncrypted(ws, 1, resp.recv)

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ error: 'this engine has no watchable desktop' })))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(opened).toBe(false)
  expect(ch.readyState).toBe(3)
  expect(ch.failure).toEqual({ reason: 'this engine has no watchable desktop', permanent: true })
})

test('CLOSE_REFUSED after msg2 reports permanent update-engine failure', async () => {
  const { ch, ws, engine, serverId } = await setup('sky-do')
  let closed = false
  ch.onclose = () => {
    closed = true
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const resp = await respondIK(msg1Frame.payload, serverId, engine.id)
  ws.deliver(encodeData(resp.msg2))
  await readEncrypted(ws, 1, resp.recv)

  // Older engine sends msg2 then immediately sends CLOSE_REFUSED for unknown mode 3.
  ws.deliver(Uint8Array.of(OP_CLOSE, CLOSE_REFUSED))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(ch.failure).toEqual({ reason: UPDATE_ENGINE_REASON, permanent: true })
})

test('PRESENCE 0 reports transient offline failure', async () => {
  const { ch, ws } = await setup('sky-do')
  let closed = false
  ch.onclose = () => {
    closed = true
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 0))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(ch.failure).toEqual({ reason: 'Connected engine is offline', permanent: false })
})

test('refreshes same-origin relay cookie once when first upgrade is refused before onopen', async () => {
  const fetchMock = vi.fn().mockResolvedValue(new Response('', { status: 200 }))
  vi.stubGlobal('fetch', fetchMock)
  vi.stubGlobal('location', { host: 'relay.test' })
  ScriptedSocket.failFirstOpen = true

  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
  }
  const ch = new LinkDesktopChannel(engine, null, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBe(2))
  expect(fetchMock).toHaveBeenCalledWith('/', { cache: 'no-store' })
  expect(ch.readyState).toBe(0)
  ch.close()
})

/** Minimal `theuth-link-2` session responder (`Noise_IKpsk2_25519_AESGCM_SHA256` + `ml_kem768.decapsulate`). */
async function respondV2Session(
  msg1: Uint8Array<ArrayBuffer>,
  responder: Identity,
  replyPayload: Uint8Array<ArrayBuffer> = utf8.encode(JSON.stringify({ name: '333', version: 'test' })),
): Promise<{
  kind: number
  modePayload: Uint8Array<ArrayBuffer>
  msg2: Uint8Array<ArrayBuffer>
  recv: CipherState
  send: CipherState
}> {
  const ss = await SymmetricState.init('Noise_IKpsk2_25519_AESGCM_SHA256')
  await ss.mixHash(await prologueV2(responder.pub, responder.mlkemPub))
  await ss.mixHash(responder.pub)
  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(re)
  await ss.mixKey(await dh(responder.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 32 + 48))
  await ss.mixKey(await dh(responder.priv, rs))
  const payload1 = await ss.decryptAndHash(msg1.subarray(32 + 48))
  const kind = payload1[0]!
  const ct = payload1.subarray(1, 1 + MLKEM768_CT_LEN)
  const modePayload = payload1.subarray(1 + MLKEM768_CT_LEN)
  const mlkemSs = new Uint8Array(ml_kem768.decapsulate(ct, responder.mlkemSecret))
  const psk = await hkdfSha256(LINK2_SALT, mlkemSs, LINK2_INFO_SESSION)

  const e = await generateIdentity()
  await ss.mixHash(e.pub)
  await ss.mixKey(e.pub)
  await ss.mixKey(await dh(e.priv, re))
  await ss.mixKey(await dh(e.priv, rs))
  await ss.mixKeyAndHash(psk)
  const msg2 = concat(e.pub, await ss.encryptAndHash(replyPayload))
  const [c1, c2] = await ss.split()
  return { kind, modePayload, msg2, recv: c1, send: c2 }
}

test('v2 mode-3 desktop channel offers SUBPROTOCOLS, runs hybrid IKpsk2 when engine.mlkemPub is set, and pumps binary', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
  }
  const ch = new LinkDesktopChannel(engine, 'sky-do-v2', {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  expect(ws.protocols).toEqual([...SUBPROTOCOLS])
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  let opened = false
  const received: Uint8Array[] = []
  ch.onopen = () => {
    opened = true
  }
  ch.onmessage = (ev) => received.push(new Uint8Array(ev.data as ArrayBuffer))

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  expect(msg1Frame.payload.length).toBe(1186) // v2 mode 3

  const resp = await respondV2Session(msg1Frame.payload, serverId)
  expect(resp.kind).toBe(LINK2_KIND_SESSION)
  expect(Array.from(resp.modePayload)).toEqual([3])

  ws.deliver(encodeData(resp.msg2))
  const openMsg = await readEncrypted(ws, 1, resp.recv)
  expect(JSON.parse(text.decode(openMsg))).toEqual({ engine: 'sky-do-v2' })

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true })))
  await vi.waitFor(() => expect(opened).toBe(true))

  const rfb = utf8.encode('RFB 003.008\n')
  await sendEncrypted(ws, resp.send, rfb)
  await vi.waitFor(() => expect(received.length).toBe(1))
  expect(received[0]).toEqual(rfb)
  ch.close()
})

test('v2 desktop channel never downgrades to link-1 when stored mlkemPub is invalid', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: 'corrupt-key',
  }
  const ch = new LinkDesktopChannel(engine, null, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  let closed = false
  ch.onclose = () => {
    closed = true
  }
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(ws.sent).toEqual([])
  expect(ch.failure).toEqual({ reason: 'Invalid stored ML-KEM public key', permanent: true })
})

/** Minimal `theuth-link-3` session responder (`Noise_IKpsk2_25519_AESGCM_SHA256` + ML-KEM-768 + ML-DSA-65). */
async function respondV3Session(
  msg1: Uint8Array<ArrayBuffer>,
  responder: Identity,
  replyPayload: Uint8Array<ArrayBuffer> = utf8.encode(JSON.stringify({ name: '333', version: 'test' })),
  opts?: { corruptSig?: boolean },
): Promise<{
  kind: number
  modePayload: Uint8Array<ArrayBuffer>
  msg2: Uint8Array<ArrayBuffer>
  engineAuthCt: Uint8Array<ArrayBuffer>
  handshakeHash: Uint8Array<ArrayBuffer>
  recv: CipherState
  send: CipherState
}> {
  const ss = await SymmetricState.init('Noise_IKpsk2_25519_AESGCM_SHA256')
  await ss.mixHash(await prologueV3(responder.pub, responder.mlkemPub, responder.mldsaPub))
  await ss.mixHash(responder.pub)
  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(re)
  await ss.mixKey(await dh(responder.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 32 + 48))
  await ss.mixKey(await dh(responder.priv, rs))
  const payload1 = await ss.decryptAndHash(msg1.subarray(32 + 48))
  const kind = payload1[0]!
  const ct = payload1.subarray(1, 1 + MLKEM768_CT_LEN)
  const modePayload = payload1.subarray(1 + MLKEM768_CT_LEN)
  const mlkemSs = new Uint8Array(ml_kem768.decapsulate(ct, responder.mlkemSecret))
  const psk = await hkdfSha256(LINK3_SALT, mlkemSs, LINK3_INFO_SESSION)

  const e = await generateIdentity()
  await ss.mixHash(e.pub)
  await ss.mixKey(e.pub)
  await ss.mixKey(await dh(e.priv, re))
  await ss.mixKey(await dh(e.priv, rs))
  await ss.mixKeyAndHash(psk)
  const msg2 = concat(e.pub, await ss.encryptAndHash(replyPayload))
  const handshakeHash = ss.h
  const [c1, c2] = await ss.split()
  const authPt = buildEngineAuth(handshakeHash, responder.mldsaSecret)
  if (opts?.corruptSig) authPt[authPt.length - 1]! ^= 0x01
  const engineAuthCt = await c2.encrypt(EMPTY, authPt)
  return { kind, modePayload, msg2, engineAuthCt, handshakeHash, recv: c1, send: c2 }
}

test('v3 mode-3 desktop channel verifies EngineAuth, sends DeviceAuth (nonce 0), pipelines open req (nonce 1), and pumps binary', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
    mldsaPub: b64url(serverId.mldsaPub),
  }
  const ch = new LinkDesktopChannel(engine, 'sky-do-v3', {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  expect(ws.protocols).toEqual([...SUBPROTOCOLS])
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  let opened = false
  const received: Uint8Array[] = []
  ch.onopen = () => {
    opened = true
  }
  ch.onmessage = (ev) => received.push(new Uint8Array(ev.data as ArrayBuffer))

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  expect(msg1Frame.payload.length).toBe(1186) // v3 mode 3

  const resp = await respondV3Session(
    msg1Frame.payload,
    serverId,
    utf8.encode(JSON.stringify({ name: '333', version: 'test', need_mldsa_pub: true })),
  )
  expect(resp.kind).toBe(LINK3_KIND_SESSION)
  expect(Array.from(resp.modePayload)).toEqual([3])

  // Deliver msg2 alone: client must NOT send DeviceAuth or open req until EngineAuth arrives.
  ws.deliver(encodeData(resp.msg2))
  await new Promise((r) => setTimeout(r, 20))
  expect(ws.sent.length).toBe(1)

  // Deliver EngineAuth (responder nonce 0): client verifies, sends DeviceAuth (TOFU, nonce 0) + open req (nonce 1).
  ws.deliver(encodeData(resp.engineAuthCt))
  await vi.waitFor(() => expect(ws.sent.length).toBe(3))
  const devAuthFrame = decodeFrame(ws.sent[1]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const devAuthPt = await resp.recv.decrypt(EMPTY, devAuthFrame.payload)
  expect(verifyDeviceAuth(devAuthPt, resp.handshakeHash, { mode: 'tofu' })).toEqual(clientId.mldsaPub)

  const openMsg = await readEncrypted(ws, 2, resp.recv)
  expect(JSON.parse(text.decode(openMsg))).toEqual({ engine: 'sky-do-v3' })

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true })))
  await vi.waitFor(() => expect(opened).toBe(true))

  const rfb = utf8.encode('RFB 003.008\n')
  await sendEncrypted(ws, resp.send, rfb)
  await vi.waitFor(() => expect(received.length).toBe(1))
  expect(received[0]).toEqual(rfb)
  ch.close()
})

test('v3 desktop channel aborts permanently on invalid EngineAuth and never downgrades on bad/missing stored keys', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
    mldsaPub: b64url(serverId.mldsaPub),
  }
  const ch = new LinkDesktopChannel(engine, 'sky-do-v3', {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  let opened = false
  let closed = false
  ch.onopen = () => {
    opened = true
  }
  ch.onclose = () => {
    closed = true
  }
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const resp = await respondV3Session(msg1Frame.payload, serverId, undefined, { corruptSig: true })
  ws.deliver(encodeData(resp.msg2))
  ws.deliver(encodeData(resp.engineAuthCt))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(opened).toBe(false)
  expect(ws.sent.length).toBe(1) // no DeviceAuth, no open request sent!
  expect(ch.failure?.permanent).toBe(true)

  // Bad mldsaPub: fails closed, sends zero frames.
  const badDsa = new LinkDesktopChannel({ ...engine, mldsaPub: 'corrupt-mldsa' }, null, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  let closed2 = false
  badDsa.onclose = () => {
    closed2 = true
  }
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBe(2))
  const ws2 = ScriptedSocket.last
  await vi.waitFor(() => expect(ws2.readyState).toBe(1))
  ws2.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(closed2).toBe(true))
  expect(ws2.sent).toEqual([])
  expect(badDsa.failure).toEqual({ reason: 'Invalid stored ML-DSA public key', permanent: true })
})

test('v3 desktop channel: CLOSE_REFUSED after DeviceAuth before ack reports connection refused, not update-engine', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: '333',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
    mldsaPub: b64url(serverId.mldsaPub),
  }
  const ch = new LinkDesktopChannel(engine, 'sky-do-v3', {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  let closed = false
  ch.onclose = () => {
    closed = true
  }
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const resp = await respondV3Session(msg1Frame.payload, serverId)
  ws.deliver(encodeData(resp.msg2))
  ws.deliver(encodeData(resp.engineAuthCt))
  await vi.waitFor(() => expect(ws.sent.length).toBe(3))

  // Engine rejects DeviceAuth with CLOSE_REFUSED before sending desktop ack.
  ws.deliver(Uint8Array.of(OP_CLOSE, CLOSE_REFUSED))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(ch.failure).toEqual({ reason: 'Desktop connection refused by engine', permanent: true })
})
