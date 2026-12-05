// Mode-4 `LinkWindowChannel` tests against an in-memory WebCrypto Noise IK responder and scripted relay socket:
// mode byte 4, WindowOpenReq/WindowMode4Ack (both wrapped `{ ok, reply }` and flattened `{ ok, ...reply }` forms),
// multi-record chunk reassembly (>64 KiB binary frames), exact ArrayBuffer delivery, synchronous send copy,
// server error ack, CLOSE_REFUSED (older engine), offline presence, and cookie refresh.

import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { afterEach, expect, test, vi } from 'vitest'
import {
  FrameFlags,
  FrameType,
  type WindowOpenReply,
  type WindowOpenReq,
  decodeWindowFrame,
  encodeClientControlFrame,
  encodeWindowFrame,
} from '@/components/window/wire'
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
import { LinkWindowChannel, MODE_WINDOW, UPDATE_ENGINE_WINDOW_REASON, WINDOW_OPEN_MS } from './window-channel'

const EMPTY = new Uint8Array(0)
const utf8 = new TextEncoder()
const text = new TextDecoder()

const SAMPLE_REQ: WindowOpenReq = {
  window_id: 'w-42',
  engine: 'studio',
  codecs: ['avc1', 'hvc1', 'jpeg'],
  prefer_hevc: false,
  max_edge: 1440,
  fps: 30,
  scale: 1,
}

const SAMPLE_REPLY: WindowOpenReply = {
  stream_id: 'ws-01',
  ws_url: null,
  codec: 'avc1',
  width_px: 1280,
  height_px: 800,
  logical_w: 1280,
  logical_h: 800,
  scale: 1,
  title: 'Untitled.txt',
  app: 'TextEdit',
  interactive: true,
  control_mode: 'pid',
  degraded_inplace: false,
  capabilities: {
    background_input: true,
    resize: true,
    virtual_display: true,
    take_control: true,
    encoder: 'videotoolbox',
    platform: 'macos',
  },
  driver_host: 'desktop',
}

async function respondIK(
  msg1: Uint8Array<ArrayBuffer>,
  responder: Identity,
  engineId: string,
  replyPayload: Uint8Array<ArrayBuffer> = utf8.encode(JSON.stringify({ name: 'studio', version: 'test' })),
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
  const asm = new Reassembler()
  let cur = index
  while (true) {
    await vi.waitFor(() => expect(ws.sent.length).toBeGreaterThan(cur))
    const frame = decodeFrame(ws.sent[cur++]!)
    expect(frame?.op).toBe('data')
    const plain = await cipher.decrypt(EMPTY, (frame as { op: 'data'; payload: Uint8Array<ArrayBuffer> }).payload)
    const whole = asm.push(plain)
    if (whole) return whole
  }
}

async function setup(req: WindowOpenReq = SAMPLE_REQ) {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
  }
  const replies: WindowOpenReply[] = []
  const ch = new LinkWindowChannel(engine, req, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
    onReply: (r) => replies.push(r),
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  await vi.waitFor(() => expect(ws.readyState).toBe(1))
  return { ch, ws, engine, serverId, replies }
}

afterEach(() => {
  vi.useRealTimers()
  ScriptedSocket.instances = []
  ScriptedSocket.failFirstOpen = false
  vi.unstubAllGlobals()
})

test('completes mode-4 handshake, reassembles multi-record binary frames, and sends client control', async () => {
  const { ch, ws, engine, serverId, replies } = await setup()
  let opened = false
  const received: ArrayBuffer[] = []
  ch.onopen = () => {
    opened = true
  }
  ch.onmessage = (ev) => {
    expect(ev.data).toBeInstanceOf(ArrayBuffer)
    received.push(ev.data as ArrayBuffer)
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const resp = await respondIK(msg1Frame.payload, serverId, engine.id)
  expect(Array.from(resp.modePayload)).toEqual([MODE_WINDOW])

  ws.deliver(encodeData(resp.msg2))
  const openMsg = await readEncrypted(ws, 1, resp.recv)
  expect(JSON.parse(text.decode(openMsg))).toEqual(SAMPLE_REQ)
  expect(opened).toBe(false)
  expect(ch.readyState).toBe(0)

  // Wrapped `{ ok: true, reply }` ack shape (§3.7).
  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true, reply: SAMPLE_REPLY })))
  await vi.waitFor(() => expect(opened).toBe(true))
  expect(ch.readyState).toBe(1)
  expect(ch.openReply).toEqual(SAMPLE_REPLY)
  expect(replies).toEqual([SAMPLE_REPLY])

  // Multi-record server → client frame (> 65_518 B) exercises Noise record splitting + reassembly.
  const bigPayload = new Uint8Array(100_000)
  for (let i = 0; i < bigPayload.length; i++) bigPayload[i] = i & 0xff
  const bigFrame = encodeWindowFrame(
    {
      frameType: FrameType.VideoKey,
      flags: FrameFlags.HIDPI_2X,
      gopId: 7,
      seq: 42,
      ptsUs: 123_456_789,
      widthPx: 2560,
      heightPx: 1600,
      logicalW: 1280,
      logicalH: 800,
    },
    bigPayload,
  )
  await sendEncrypted(ws, resp.send, bigFrame)
  await vi.waitFor(() => expect(received.length).toBe(1))
  const decoded = decodeWindowFrame(received[0]!)
  expect(decoded.header.frameType).toBe(FrameType.VideoKey)
  expect(decoded.header.gopId).toBe(7)
  expect(decoded.header.seq).toBe(42)
  expect(decoded.header.ptsUs).toBe(123_456_789)
  expect(decoded.payload.byteLength).toBe(100_000)
  expect(decoded.payload[99_999]).toBe(99_999 & 0xff)

  // Client → server control frame: mutate buffer immediately after send() to prove synchronous copy.
  const ctrl = encodeClientControlFrame({ op: 'request_idr' }, 9)
  const expectedCtrl = new Uint8Array(ctrl)
  ch.send(ctrl)
  ctrl.fill(0)
  const sentCtrl = await readEncrypted(ws, 2, resp.recv)
  expect(Array.from(sentCtrl)).toEqual(Array.from(expectedCtrl))

  ch.close()
})

test('accepts flattened `{ ok: true, ...WindowOpenReply }` ack shape', async () => {
  const { ch, ws, engine, serverId } = await setup()
  let opened = false
  ch.onopen = () => {
    opened = true
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const resp = await respondIK(msg1Frame.payload, serverId, engine.id)
  ws.deliver(encodeData(resp.msg2))
  await readEncrypted(ws, 1, resp.recv)

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true, ...SAMPLE_REPLY })))
  await vi.waitFor(() => expect(opened).toBe(true))
  expect(ch.openReply).toEqual(SAMPLE_REPLY)
  ch.close()
})

test('server error ack triggers permanent failure and never calls onopen', async () => {
  const { ch, ws, engine, serverId } = await setup()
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

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ error: 'remote windows are disabled' })))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(opened).toBe(false)
  expect(ch.readyState).toBe(3)
  expect(ch.failure).toEqual({ reason: 'remote windows are disabled', permanent: true })
})

test('CLOSE_REFUSED after msg2 reports permanent update-engine failure', async () => {
  const { ch, ws, engine, serverId } = await setup()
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

  ws.deliver(Uint8Array.of(OP_CLOSE, CLOSE_REFUSED))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(ch.failure).toEqual({ reason: UPDATE_ENGINE_WINDOW_REASON, permanent: true })
})

test('PRESENCE 0 reports transient offline failure', async () => {
  const { ch, ws } = await setup()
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
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
  }
  const ch = new LinkWindowChannel(engine, SAMPLE_REQ, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBe(2))
  expect(fetchMock).toHaveBeenCalledWith('/', { cache: 'no-store' })
  expect(ch.readyState).toBe(0)
  ch.close()
})

test('re-arms handshake watchdog to 30 s after Noise IK completes while waiting for window open ack', async () => {
  expect(WINDOW_OPEN_MS).toBe(30_000)
  vi.useFakeTimers()
  const { ch, ws, engine, serverId } = await setup()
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

  // Advance close to the 10 s IK handshake timeout before msg2 arrives.
  await vi.advanceTimersByTimeAsync(9_000)
  expect(closed).toBe(false)

  // Noise IK completes -> watchdog must re-arm to 30 s (WINDOW_OPEN_MS).
  ws.deliver(encodeData(resp.msg2))
  await readEncrypted(ws, 1, resp.recv)

  // Advancing 20 s past IK completion (well beyond the 10 s HANDSHAKE_MS) must NOT time out.
  await vi.advanceTimersByTimeAsync(20_000)
  expect(closed).toBe(false)
  expect(ch.failure).toBeNull()

  // Delivering the open ack at 20 s succeeds cleanly.
  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true, reply: SAMPLE_REPLY })))
  await vi.waitFor(() => expect(opened).toBe(true))
  expect(ch.readyState).toBe(1)

  // Once open, watchdog is disarmed even past 30 s.
  await vi.advanceTimersByTimeAsync(60_000)
  expect(closed).toBe(false)
  ch.close()
})

test('times out after 30 s when window open ack never arrives post-IK', async () => {
  vi.useFakeTimers()
  const { ch, ws, engine, serverId } = await setup()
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

  // Still armed well past the 10 s IK handshake timeout (up to ~29 s post-IK).
  await vi.advanceTimersByTimeAsync(WINDOW_OPEN_MS - 1_000)
  expect(closed).toBe(false)
  await vi.advanceTimersByTimeAsync(1_000)
  expect(closed).toBe(true)
  expect(ch.failure).toEqual({ reason: 'Timed out waiting for window open', permanent: false })
})

/** Minimal `theuth-link-2` session responder (`Noise_IKpsk2_25519_AESGCM_SHA256` + `ml_kem768.decapsulate`). */
async function respondV2Session(
  msg1: Uint8Array<ArrayBuffer>,
  responder: Identity,
  replyPayload: Uint8Array<ArrayBuffer> = utf8.encode(JSON.stringify({ name: 'studio', version: 'test' })),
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

test('v2 mode-4 window channel offers SUBPROTOCOLS, runs hybrid IKpsk2 when engine.mlkemPub is set, and opens', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
  }
  const ch = new LinkWindowChannel(engine, SAMPLE_REQ, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  expect(ws.protocols).toEqual([...SUBPROTOCOLS])
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  let opened = false
  ch.onopen = () => {
    opened = true
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  expect(msg1Frame.payload.length).toBe(1186) // v2 mode 4

  const resp = await respondV2Session(msg1Frame.payload, serverId)
  expect(resp.kind).toBe(LINK2_KIND_SESSION)
  expect(Array.from(resp.modePayload)).toEqual([MODE_WINDOW])

  ws.deliver(encodeData(resp.msg2))
  const openMsg = await readEncrypted(ws, 1, resp.recv)
  expect(JSON.parse(text.decode(openMsg))).toEqual(SAMPLE_REQ)

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true, reply: SAMPLE_REPLY })))
  await vi.waitFor(() => expect(opened).toBe(true))
  expect(ch.openReply).toEqual(SAMPLE_REPLY)
  ch.close()
})

test('v2 window channel never downgrades to link-1 when stored mlkemPub is invalid', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: 'corrupt-key',
  }
  const ch = new LinkWindowChannel(engine, SAMPLE_REQ, {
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
  replyPayload: Uint8Array<ArrayBuffer> = utf8.encode(JSON.stringify({ name: 'studio', version: 'test' })),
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

test('v3 mode-4 window channel verifies EngineAuth, sends DeviceAuth (nonce 0), pipelines WindowOpenReq (nonce 1), and opens', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
    mldsaPub: b64url(serverId.mldsaPub),
  }
  const ch = new LinkWindowChannel(engine, SAMPLE_REQ, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBeGreaterThan(0))
  const ws = ScriptedSocket.last
  expect(ws.protocols).toEqual([...SUBPROTOCOLS])
  await vi.waitFor(() => expect(ws.readyState).toBe(1))

  let opened = false
  ch.onopen = () => {
    opened = true
  }

  ws.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(ws.sent.length).toBe(1))
  const msg1Frame = decodeFrame(ws.sent[0]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  expect(msg1Frame.payload.length).toBe(1186) // v3 mode 4

  const resp = await respondV3Session(msg1Frame.payload, serverId)
  expect(resp.kind).toBe(LINK3_KIND_SESSION)
  expect(Array.from(resp.modePayload)).toEqual([MODE_WINDOW])

  // Deliver msg2 alone: no DeviceAuth or WindowOpenReq until EngineAuth verifies.
  ws.deliver(encodeData(resp.msg2))
  await new Promise((r) => setTimeout(r, 20))
  expect(ws.sent.length).toBe(1)

  ws.deliver(encodeData(resp.engineAuthCt))
  await vi.waitFor(() => expect(ws.sent.length).toBe(3))
  const devAuthFrame = decodeFrame(ws.sent[1]!) as { op: 'data'; payload: Uint8Array<ArrayBuffer> }
  const devAuthPt = await resp.recv.decrypt(EMPTY, devAuthFrame.payload)
  expect(verifyDeviceAuth(devAuthPt, resp.handshakeHash, { mode: 'pinned', pinnedMldsaPub: clientId.mldsaPub })).toEqual(
    clientId.mldsaPub,
  )

  const openMsg = await readEncrypted(ws, 2, resp.recv)
  expect(JSON.parse(text.decode(openMsg))).toEqual(SAMPLE_REQ)

  await sendEncrypted(ws, resp.send, utf8.encode(JSON.stringify({ ok: true, reply: SAMPLE_REPLY })))
  await vi.waitFor(() => expect(opened).toBe(true))
  expect(ch.openReply).toEqual(SAMPLE_REPLY)
  ch.close()
})

test('v3 window channel aborts permanently on invalid EngineAuth and never downgrades on bad/missing stored keys', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
    mldsaPub: b64url(serverId.mldsaPub),
  }
  const ch = new LinkWindowChannel(engine, SAMPLE_REQ, {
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
  expect(ws.sent.length).toBe(1) // no DeviceAuth, no WindowOpenReq sent!
  expect(ch.failure?.permanent).toBe(true)

  // Missing mlkemPub when mldsaPub is set: fails closed, sends zero frames.
  const missingKem = new LinkWindowChannel({ ...engine, mlkemPub: undefined }, SAMPLE_REQ, {
    ws: ScriptedSocket as unknown as typeof WebSocket,
    identity: async () => clientId,
  })
  let closed2 = false
  missingKem.onclose = () => {
    closed2 = true
  }
  await vi.waitFor(() => expect(ScriptedSocket.instances.length).toBe(2))
  const ws2 = ScriptedSocket.last
  await vi.waitFor(() => expect(ws2.readyState).toBe(1))
  ws2.deliver(Uint8Array.of(OP_PRESENCE, 1))
  await vi.waitFor(() => expect(closed2).toBe(true))
  expect(ws2.sent).toEqual([])
  expect(missingKem.failure).toEqual({ reason: 'Missing stored ML-KEM public key', permanent: true })
})

test('v3 window channel: CLOSE_REFUSED after DeviceAuth before ack reports connection refused, not update-engine', async () => {
  const clientId = await generateIdentity()
  const serverId = await generateIdentity()
  const engine: Engine = {
    id: b64url(serverId.pub),
    name: 'studio',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
    kind: 'engine',
    mlkemPub: b64url(serverId.mlkemPub),
    mldsaPub: b64url(serverId.mldsaPub),
  }
  const ch = new LinkWindowChannel(engine, SAMPLE_REQ, {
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

  // Engine rejects DeviceAuth with CLOSE_REFUSED before sending window ack.
  ws.deliver(Uint8Array.of(OP_CLOSE, CLOSE_REFUSED))
  await vi.waitFor(() => expect(closed).toBe(true))
  expect(ch.failure).toEqual({ reason: 'Window connection refused by engine', permanent: true })
})
