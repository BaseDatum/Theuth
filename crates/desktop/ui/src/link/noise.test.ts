// Cacophony's published vectors (`vectors/cacophony.txt`) for the two patterns
// the device runs as initiator, plus `theuth-link-2` (241) HKDF, prologue,
// ML-KEM-768 hybrid `IKpsk2` session/pair round trips, deterministic seams, and tamper cases.
import { createHash, createPrivateKey, createPublicKey, hkdfSync } from 'node:crypto'
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { expect, test } from 'vitest'
import {
  MLDSA65_PK_LEN,
  MLDSA65_SIG_LEN,
  MLKEM768_CT_LEN,
  MLKEM768_PK_LEN,
  type X25519Keypair,
  b64url,
  generateIdentity,
  importPrivate,
  mldsaKeypairFromSeed,
  mlkemKeypairFromSeed,
} from './keys'
import {
  AUTH_FLAG_PK,
  AUTH_VERSION_V3,
  type CipherState,
  DEVICE_AUTH_TAG_V3,
  ENGINE_AUTH_TAG_V3,
  LINK2_INFO_PAIR,
  LINK2_INFO_SESSION,
  LINK2_INFO_UPLINK,
  LINK2_KIND_PAIR,
  LINK2_KIND_SESSION,
  LINK2_SALT,
  LINK3_INFO_PAIR,
  LINK3_INFO_SESSION,
  LINK3_KIND_PAIR,
  LINK3_KIND_SESSION,
  LINK3_SALT,
  SymmetricState,
  buildDeviceAuth,
  buildEngineAuth,
  concat,
  decodeDeviceAuth,
  decodeEngineAuth,
  dh,
  encodeDeviceAuth,
  encodeEngineAuth,
  handshakeIK,
  handshakeIKpsk2,
  handshakeV2Pair,
  handshakeV2Session,
  handshakeV3Pair,
  handshakeV3Session,
  hkdfSha256,
  prologue,
  prologueV2,
  prologueV3,
  prologueV3FromHash,
  sha256,
  verifyDeviceAuth,
  verifyEngineAuth,
} from './noise'

const hex = (s: string) => Uint8Array.from(Buffer.from(s, 'hex'))
const toHex = (b: Uint8Array<ArrayBuffer>) => Buffer.from(b).toString('hex')
const utf8 = new TextEncoder()
const text = new TextDecoder()
const EMPTY = new Uint8Array(0)

/** Raw private → `{ priv, pub }` (public derived through node:crypto; WebCrypto cannot). */
async function keypair(raw: string): Promise<X25519Keypair> {
  const priv = await importPrivate(hex(raw))
  const der = Buffer.concat([Buffer.from('302e020100300506032b656e04220420', 'hex'), Buffer.from(raw, 'hex')])
  const pub = createPublicKey(createPrivateKey({ key: der, format: 'der', type: 'pkcs8' })).export({ type: 'spki', format: 'der' })
  return { priv, pub: Uint8Array.from(pub.subarray(-32)) }
}

type Vector = { psk?: string; hash: string; messages: [string, string][] }
const COMMON = {
  prologue: '4a6f686e2047616c74',
  initStatic: 'e61ef9919cde45dd5f82166404bd08e38bceb5dfdfded0a34c8df7ed542214d1',
  initEphemeral: '893e28b9dc6ca8d611ab664754b8ceb7bac5117349a4439a6b0569da977c464a',
  respStatic: '31e0303fd6418d2f8c0e78b91f22e8caed0fbe48656dcf4767e4834f701b8f62',
}
const VECTORS: Record<string, Vector> = {
  Noise_IK_25519_AESGCM_SHA256: {
    hash: '669c8640d9e42a3cda2f232f78597ceefb01daa6e3df81181ccce6fc6b5026bf',
    messages: [
      ['4c756477696720766f6e204d69736573', 'ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c79444e417bc55c7a8166c993356c1be41ef67818a292426f301556c7f26b21d25ddb097153891a9a956cff47b83e63ad8d701c1342c209cff1ca5ecd43402762ac249e3bd3a4c0a145fe07cb5dae28ea13a3'],
      ['4d757272617920526f746862617264', '95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f144808843af2ccf9972e22afc67aeafcd25162f7f98c363b7762e3e4cb7d272e39f27a5'],
      ['462e20412e20486179656b', '66acfc92e3197de166809e6d4d5d003dcc819a84bc3522ca53c9d9'],
      ['4361726c204d656e676572', '71f89aa6533a6de70b0826864dd75f60806ee40170c16290189eb3'],
      ['4a65616e2d426170746973746520536179', '4795a3423550c8bf00386bd496a3e2c76c10669d2a75ab8f79b5094c5412a25705'],
      ['457567656e2042f6686d20766f6e2042617765726b', 'aa0bb39097555c918e40be82abc2b909eb79d9eb87adb07e268fc37323a6cf904fd01fb391'],
    ],
  },
  Noise_IKpsk2_25519_AESGCM_SHA256: {
    psk: '54686973206973206d7920417573747269616e20706572737065637469766521',
    hash: '48c3f1eb397c797af6b139032c6074cb41282ff033ee25d5aee4a4badd3a2c3f',
    messages: [
      ['4c756477696720766f6e204d69736573', 'ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c79445a1baf339186d7867062b0dd31f5de322d370165d217939b2b7ed9e2bae7840458ea65c2ce1554e0e8077fe7334c4bd514c658fd04d97b86d216f58f59714a7e24144155045c8f36bed85a2cb0fd9af7'],
      ['4d757272617920526f746862617264', '95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f1448088432fe8d675e949799d2a968211a66cc7ba2b0f4cad8eda3c2bd37eae737bbf88'],
      ['462e20412e20486179656b', '38cbf3835c78b7802df0dd0d9640ff8575debd0cb61cfb52590da1'],
      ['4361726c204d656e676572', 'ffc365ff6955fc66c5d809b31ac995f812c5770bd29f0df12f0ffd'],
      ['4a65616e2d426170746973746520536179', 'a7f2828174c4ead2491ffeb77c41c890fd1229ee36f23ccb9066a795daff1cad6b'],
      ['457567656e2042f6686d20766f6e2042617765726b', '3b86963d5c0e6e3b4153d77153836606393eefc4e5e6dae97796552d1265839ee3825cb80c'],
    ],
  },
}

for (const [name, v] of Object.entries(VECTORS)) {
  test(`${name}: initiator matches the cacophony vector`, async () => {
    const [m1, m2, ...transport] = v.messages
    const input = {
      s: await keypair(COMMON.initStatic),
      ephemeral: await keypair(COMMON.initEphemeral),
      rs: hex(COMMON.respStatic),
      prologue: hex(COMMON.prologue),
      payload: hex(m1![0]),
    }
    const hs = v.psk ? await handshakeIKpsk2(input, hex(v.psk)) : await handshakeIK(input)
    expect(toHex(hs.message)).toBe(m1![1])
    const session = await hs.finish(hex(m2![1]))
    expect(toHex(session.payload)).toBe(m2![0])
    expect(toHex(session.handshakeHash)).toBe(v.hash)
    // Transport messages alternate initiator → responder → …
    for (const [i, [payload, ciphertext]] of transport.entries()) {
      if (i % 2 === 0) expect(toHex(await session.send.encrypt(new Uint8Array(), hex(payload)))).toBe(ciphertext)
      else expect(toHex(await session.recv.decrypt(new Uint8Array(), hex(ciphertext)))).toBe(payload)
    }
  })
}

test('IK: a tampered message 2 fails to decrypt', async () => {
  const v = VECTORS.Noise_IK_25519_AESGCM_SHA256!
  const hs = await handshakeIK({
    s: await keypair(COMMON.initStatic),
    ephemeral: await keypair(COMMON.initEphemeral),
    rs: hex(COMMON.respStatic),
    prologue: hex(COMMON.prologue),
    payload: hex(v.messages[0]![0]),
  })
  const bad = hex(v.messages[1]![1])
  bad[bad.length - 1]! ^= 1
  await expect(hs.finish(bad)).rejects.toThrow()
})

test('prologue is "theuth-link-1" followed by the engine id', () => {
  expect(new TextDecoder().decode(prologue('abc'))).toBe('theuth-link-1abc')
})

// ---- theuth-link-2 (design 241) ----

test('hkdfSha256 matches RFC 5869 test vectors (A.1 and A.3) and node:crypto hkdfSync', async () => {
  // RFC 5869 Appendix A.1 (Test Case 1, SHA-256, first 32 bytes of OKM).
  const ikm1 = hex('0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b')
  const salt1 = hex('000102030405060708090a0b0c')
  const info1 = hex('f0f1f2f3f4f5f6f7f8f9')
  expect(toHex(await hkdfSha256(salt1, ikm1, info1))).toBe(
    '3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf',
  )

  // RFC 5869 Appendix A.3 (Test Case 3, zero-length salt & info, first 32 bytes of OKM).
  expect(toHex(await hkdfSha256(EMPTY, ikm1, EMPTY))).toBe(
    '8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d',
  )

  // Cross-check link-2 domain separations against node:crypto hkdfSync.
  const ss = new Uint8Array(32).fill(0x5a)
  const psk = new Uint8Array(32).fill(0xa5)
  for (const [ikm, info] of [
    [concat(psk, ss), LINK2_INFO_PAIR],
    [ss, LINK2_INFO_SESSION],
    [ss, LINK2_INFO_UPLINK],
  ] as const) {
    const expected = new Uint8Array(hkdfSync('sha256', ikm, LINK2_SALT, info, 32))
    expect(await hkdfSha256(LINK2_SALT, ikm, info)).toEqual(expected)
  }
})

test('prologueV2 is 88 bytes: "theuth-link-2" || base64url(x25519_pub) || SHA-256(mlkem_pub)', async () => {
  const xPub = new Uint8Array(32)
  for (let i = 0; i < 32; i++) xPub[i] = i + 1
  const { mlkemPub } = mlkemKeypairFromSeed(new Uint8Array(64).fill(3))

  const pFromBytes = await prologueV2(xPub, mlkemPub)
  const pFromId = await prologueV2(b64url(xPub), mlkemPub)
  expect(pFromBytes).toEqual(pFromId)
  expect(pFromBytes.length).toBe(88)
  expect(text.decode(pFromBytes.subarray(0, 13))).toBe('theuth-link-2')
  expect(text.decode(pFromBytes.subarray(13, 56))).toBe(b64url(xPub))
  const expectedHash = new Uint8Array(createHash('sha256').update(mlkemPub).digest())
  expect(pFromBytes.subarray(56, 88)).toEqual(expectedHash)

  await expect(prologueV2(new Uint8Array(31), mlkemPub)).rejects.toThrow()
  await expect(prologueV2(xPub, new Uint8Array(MLKEM768_PK_LEN - 1))).rejects.toThrow()
})

/** In-test `theuth-link-2` responder (`Noise_IKpsk2_25519_AESGCM_SHA256` + `ml_kem768.decapsulate`). */
async function respondV2(
  responder: { priv: CryptoKey; pub: Uint8Array<ArrayBuffer>; mlkemPub: Uint8Array<ArrayBuffer>; mlkemSecret: Uint8Array<ArrayBuffer> },
  msg1: Uint8Array<ArrayBuffer>,
  opts: {
    pairingPsk?: Uint8Array<ArrayBuffer>
    replyPayload: Uint8Array<ArrayBuffer>
    ephemeral?: X25519Keypair
    /** Test seam to tamper with `ct` right before decapsulation (exercises ML-KEM implicit rejection). */
    tamperCtByte?: number
  },
): Promise<{
  kind: number
  mode?: number
  hello?: Uint8Array<ArrayBuffer>
  rs: Uint8Array<ArrayBuffer>
  msg2: Uint8Array<ArrayBuffer>
  handshakeHash: Uint8Array<ArrayBuffer>
  send: CipherState
  recv: CipherState
}> {
  const ss = await SymmetricState.init('Noise_IKpsk2_25519_AESGCM_SHA256')
  await ss.mixHash(await prologueV2(responder.pub, responder.mlkemPub))
  await ss.mixHash(responder.pub)

  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(re)
  await ss.mixKey(await dh(responder.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 80))
  await ss.mixKey(await dh(responder.priv, rs))
  const payload1 = await ss.decryptAndHash(msg1.subarray(80))

  const kind = payload1[0]!
  const ct = new Uint8Array(payload1.subarray(1, 1 + MLKEM768_CT_LEN))
  const tail = payload1.subarray(1 + MLKEM768_CT_LEN)
  if (opts.tamperCtByte !== undefined) ct[opts.tamperCtByte]! ^= 0x01

  const mlkemSs = new Uint8Array(ml_kem768.decapsulate(ct, responder.mlkemSecret))
  let psk: Uint8Array<ArrayBuffer>
  let mode: number | undefined
  let hello: Uint8Array<ArrayBuffer> | undefined
  if (kind === LINK2_KIND_SESSION) {
    if (tail.length > 1) throw new Error('invalid v2 session tail')
    mode = tail.length === 0 ? 0 : tail[0]!
    psk = await hkdfSha256(LINK2_SALT, mlkemSs, LINK2_INFO_SESSION)
  } else if (kind === LINK2_KIND_PAIR) {
    if (!opts.pairingPsk) throw new Error('missing pairing PSK')
    hello = tail
    psk = await hkdfSha256(LINK2_SALT, concat(opts.pairingPsk, mlkemSs), LINK2_INFO_PAIR)
  } else {
    throw new Error(`unknown v2 kind: ${kind}`)
  }

  const e = opts.ephemeral ?? (await generateIdentity())
  await ss.mixHash(e.pub)
  await ss.mixKey(e.pub)
  await ss.mixKey(await dh(e.priv, re))
  await ss.mixKey(await dh(e.priv, rs))
  await ss.mixKeyAndHash(psk)
  const msg2 = concat(e.pub, await ss.encryptAndHash(opts.replyPayload))
  const [c1, c2] = await ss.split()
  return { kind, mode, hello, rs, msg2, handshakeHash: ss.h, send: c2, recv: c1 }
}

test('v2 session round trip (modes 0, 3, 4) with deterministic seams and bidirectional transport', async () => {
  const initStatic = await keypair(COMMON.initStatic)
  const initEph = await keypair(COMMON.initEphemeral)
  const respStatic = await keypair(COMMON.respStatic)
  const respKem = mlkemKeypairFromSeed(new Uint8Array(64).fill(0x11))
  const responder = { ...respStatic, ...respKem }
  const kemSeed = new Uint8Array(32).fill(0x22)
  const respEph = await keypair('0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20')

  for (const mode of [0, 3, 4] as const) {
    const hs1 = await handshakeV2Session({
      s: initStatic,
      rs: responder.pub,
      rsMlkem: responder.mlkemPub,
      mode,
      ephemeral: initEph,
      kemSeed,
    })
    // 32(e) + 48(enc s) + 1(kind) + 1088(ct) + (0|1)(mode) + 16(tag) = 1185 | 1186 bytes.
    expect(hs1.message.length).toBe(mode === 0 ? 1185 : 1186)

    // Deterministic seam: identical inputs produce byte-identical msg1.
    const hsDup = await handshakeV2Session({
      s: initStatic,
      rs: responder.pub,
      rsMlkem: responder.mlkemPub,
      mode,
      ephemeral: initEph,
      kemSeed,
    })
    expect(hsDup.message).toEqual(hs1.message)

    const helloReply = utf8.encode(JSON.stringify({ name: 'Engine', version: '2.0' }))
    const resp = await respondV2(responder, hs1.message, { replyPayload: helloReply, ephemeral: respEph })
    expect(resp.kind).toBe(LINK2_KIND_SESSION)
    expect(resp.mode).toBe(mode)
    expect(resp.rs).toEqual(initStatic.pub)

    const session = await hs1.finish(resp.msg2)
    expect(session.payload).toEqual(helloReply)
    expect(session.handshakeHash).toEqual(resp.handshakeHash)

    // Bidirectional transport encryption/decryption.
    const c2s = utf8.encode(`ping-mode-${mode}`)
    const s2c = utf8.encode(`pong-mode-${mode}`)
    expect(await resp.recv.decrypt(EMPTY, await session.send.encrypt(EMPTY, c2s))).toEqual(c2s)
    expect(await session.recv.decrypt(EMPTY, await resp.send.encrypt(EMPTY, s2c))).toEqual(s2c)
  }
})

test('v2 pair round trip and wrong pairing PSK rejection', async () => {
  const device = await generateIdentity()
  const responder = await generateIdentity()
  const pairingPsk = new Uint8Array(32).fill(0x77)
  const kemSeed = new Uint8Array(32).fill(0x33)
  const hello = utf8.encode(JSON.stringify({ name: 'Phone', platform: 'ios', pending: 'p1', mlkem_pub: b64url(device.mlkemPub) }))
  const accept = utf8.encode(JSON.stringify({ name: 'Home Mac' }))

  const hs = await handshakeV2Pair({
    s: device,
    rs: responder.pub,
    rsMlkem: responder.mlkemPub,
    pairingPsk,
    hello,
    kemSeed,
  })
  expect(hs.message.length).toBe(32 + 48 + 1 + MLKEM768_CT_LEN + hello.length + 16)

  const resp = await respondV2(responder, hs.message, { pairingPsk, replyPayload: accept })
  expect(resp.kind).toBe(LINK2_KIND_PAIR)
  expect(resp.hello).toEqual(hello)
  expect(resp.rs).toEqual(device.pub)

  const session = await hs.finish(resp.msg2)
  expect(session.payload).toEqual(accept)
  expect(session.handshakeHash).toEqual(resp.handshakeHash)
  const firstReq = utf8.encode('{"jsonrpc":"2.0","id":1,"method":"info","params":[]}')
  expect(await resp.recv.decrypt(EMPTY, await session.send.encrypt(EMPTY, firstReq))).toEqual(firstReq)

  // Wrong pairing PSK → responder produces msg2 with mismatched psk2 → initiator rejects msg2.
  const hsBad = await handshakeV2Pair({
    s: device,
    rs: responder.pub,
    rsMlkem: responder.mlkemPub,
    pairingPsk: new Uint8Array(32).fill(0x88),
    hello,
  })
  const respBad = await respondV2(responder, hsBad.message, { pairingPsk, replyPayload: accept })
  await expect(hsBad.finish(respBad.msg2)).rejects.toThrow()
})

test('v2 tamper: flipped ct byte triggers ML-KEM implicit rejection so msg2 fails; wire tamper fails msg1', async () => {
  const device = await generateIdentity()
  const responder = await generateIdentity()

  // 1. Flipped ct byte during decapsulation → implicit rejection yields wrong ss → wrong psk2 → msg2 AEAD fails.
  const hs = await handshakeV2Session({ s: device, rs: responder.pub, rsMlkem: responder.mlkemPub })
  const resp = await respondV2(responder, hs.message, {
    replyPayload: utf8.encode(JSON.stringify({ name: 'Engine', version: '2.0' })),
    tamperCtByte: 42,
  })
  await expect(hs.finish(resp.msg2)).rejects.toThrow()

  // 2. Wire bit-flip inside encrypted msg1 payload (ct region) → responder rejects msg1 immediately.
  const tamperedMsg1 = new Uint8Array(hs.message)
  tamperedMsg1[100]! ^= 0x01
  await expect(
    respondV2(responder, tamperedMsg1, { replyPayload: utf8.encode('{}') }),
  ).rejects.toThrow()
})

// ---- theuth-link-3 (design 241: ML-DSA-65 hybrid authentication) ----

test('prologueV3 is 120 bytes: "theuth-link-3" || base64url(x25519_pub) || SHA-256(mlkem_pub) || SHA-256(mldsa_pub)', async () => {
  const xPub = new Uint8Array(32)
  for (let i = 0; i < 32; i++) xPub[i] = i + 1
  const { mlkemPub } = mlkemKeypairFromSeed(new Uint8Array(64).fill(3))
  const { mldsaPub } = mldsaKeypairFromSeed(new Uint8Array(32).fill(4))
  const expectedKemHash = new Uint8Array(createHash('sha256').update(mlkemPub).digest())
  const expectedDsaHash = new Uint8Array(createHash('sha256').update(mldsaPub).digest())

  const pFromBytes = await prologueV3(xPub, mlkemPub, mldsaPub)
  const pFromId = await prologueV3(b64url(xPub), mlkemPub, mldsaPub)
  const pFromHash = await prologueV3FromHash(xPub, mlkemPub, expectedDsaHash)
  expect(pFromBytes).toEqual(pFromId)
  expect(pFromBytes).toEqual(pFromHash)
  expect(pFromBytes.length).toBe(120)
  expect(text.decode(pFromBytes.subarray(0, 13))).toBe('theuth-link-3')
  expect(text.decode(pFromBytes.subarray(13, 56))).toBe(b64url(xPub))
  expect(pFromBytes.subarray(56, 88)).toEqual(expectedKemHash)
  expect(pFromBytes.subarray(88, 120)).toEqual(expectedDsaHash)

  // Distinct domain separation vs link-2 HKDF salt.
  expect(text.decode(LINK3_SALT)).toBe('theuth-link-3')
  expect(ENGINE_AUTH_TAG_V3.length).toBe(26)
  expect(DEVICE_AUTH_TAG_V3.length).toBe(26)
  expect(text.decode(ENGINE_AUTH_TAG_V3)).toBe('theuth-link-3/engine-auth\0')
  expect(text.decode(DEVICE_AUTH_TAG_V3)).toBe('theuth-link-3/device-auth\0')

  await expect(prologueV3(new Uint8Array(31), mlkemPub, mldsaPub)).rejects.toThrow()
  await expect(prologueV3(xPub, new Uint8Array(MLKEM768_PK_LEN - 1), mldsaPub)).rejects.toThrow()
  await expect(prologueV3(xPub, mlkemPub, new Uint8Array(MLDSA65_PK_LEN - 1))).rejects.toThrow()
  await expect(prologueV3FromHash(xPub, mlkemPub, new Uint8Array(31))).rejects.toThrow()
})

test('EngineAuth and DeviceAuth codecs: flags, lengths, reserved bits rejected, cross-tag replay rejected', async () => {
  const { mldsaPub, mldsaSecret } = mldsaKeypairFromSeed(new Uint8Array(32).fill(0x19))
  const h = new Uint8Array(32).fill(0xab)

  // 1. Session EngineAuth (flags = 0x00, 3311 B)
  const engSession = buildEngineAuth(h, mldsaSecret, { deterministic: true })
  expect(engSession.length).toBe(3311)
  expect(engSession[0]).toBe(AUTH_VERSION_V3)
  expect(engSession[1]).toBe(0x00)
  const decEngSession = decodeEngineAuth(engSession)
  expect(decEngSession.flags).toBe(0x00)
  expect(decEngSession.pk).toBeUndefined()
  expect(decEngSession.sig.length).toBe(MLDSA65_SIG_LEN)
  expect(await verifyEngineAuth(engSession, h, { mode: 'session', pinnedMldsaPub: mldsaPub })).toEqual(mldsaPub)

  // 2. Pairing EngineAuth (flags = 0x01, 5263 B)
  const engPair = buildEngineAuth(h, mldsaSecret, { pk: mldsaPub, deterministic: true })
  expect(engPair.length).toBe(5263)
  expect(engPair[0]).toBe(AUTH_VERSION_V3)
  expect(engPair[1]).toBe(AUTH_FLAG_PK)
  const decEngPair = decodeEngineAuth(engPair)
  expect(decEngPair.flags).toBe(AUTH_FLAG_PK)
  expect(decEngPair.pk).toEqual(mldsaPub)
  const expectedHash = await sha256(mldsaPub)
  expect(await verifyEngineAuth(engPair, h, { mode: 'pair', expectedMldsaHash: expectedHash })).toEqual(mldsaPub)

  // 3. DeviceAuth without PK (3311 B) & TOFU with PK (5263 B)
  const devPinned = buildDeviceAuth(h, mldsaSecret, { deterministic: true })
  expect(devPinned.length).toBe(3311)
  expect(decodeDeviceAuth(devPinned).flags).toBe(0x00)
  expect(verifyDeviceAuth(devPinned, h, { mode: 'pinned', pinnedMldsaPub: mldsaPub })).toEqual(mldsaPub)

  const devTofu = buildDeviceAuth(h, mldsaSecret, { pk: mldsaPub, deterministic: true })
  expect(devTofu.length).toBe(5263)
  expect(decodeDeviceAuth(devTofu).flags).toBe(AUTH_FLAG_PK)
  expect(verifyDeviceAuth(devTofu, h, { mode: 'tofu' })).toEqual(mldsaPub)

  // 4. Reject reserved flag bits (bits 1..7), bad version, wrong lengths.
  for (const badFlag of [0x02, 0x03, 0x04, 0x80, 0xff]) {
    const mutated = new Uint8Array(engSession)
    mutated[1] = badFlag
    expect(() => decodeEngineAuth(mutated)).toThrow(/reserved/)
    expect(() => decodeDeviceAuth(mutated)).toThrow(/reserved/)
  }
  const badVer = new Uint8Array(engSession)
  badVer[0] = 0x02
  expect(() => decodeEngineAuth(badVer)).toThrow(/version/)
  expect(() => decodeEngineAuth(engSession.subarray(0, 3310))).toThrow(/length/)
  expect(() => decodeEngineAuth(concat(engSession, Uint8Array.of(0)))).toThrow(/length/)
  expect(() => decodeEngineAuth(engPair.subarray(0, 5262))).toThrow(/length/)
  expect(() => encodeEngineAuth(new Uint8Array(10))).toThrow()
  expect(() => encodeDeviceAuth(new Uint8Array(MLDSA65_SIG_LEN), new Uint8Array(10))).toThrow()

  // 5. Strict PK_PRESENT mode enforcement.
  await expect(verifyEngineAuth(engSession, h, { mode: 'pair', expectedMldsaHash: expectedHash })).rejects.toThrow(/PK_PRESENT/)
  await expect(verifyEngineAuth(engPair, h, { mode: 'session', pinnedMldsaPub: mldsaPub })).rejects.toThrow(/PK_PRESENT/)
  expect(() => verifyDeviceAuth(devPinned, h, { mode: 'tofu' })).toThrow(/PK_PRESENT/)
  expect(() => verifyDeviceAuth(devTofu, h, { mode: 'pinned', pinnedMldsaPub: mldsaPub })).toThrow(/PK_PRESENT/)

  // 6. Wrong mldsa_hash on pairing rejected before verify.
  const wrongHash = new Uint8Array(expectedHash)
  wrongHash[0]! ^= 0xff
  await expect(verifyEngineAuth(engPair, h, { mode: 'pair', expectedMldsaHash: wrongHash })).rejects.toThrow(/hash mismatch/)

  // 7. 1-bit flip in signature rejected.
  const badSig = new Uint8Array(engSession)
  badSig[100]! ^= 0x01
  await expect(verifyEngineAuth(badSig, h, { mode: 'session', pinnedMldsaPub: mldsaPub })).rejects.toThrow(/signature invalid/)

  // 8. Cross-tag replay (EngineAuth signature replayed as DeviceAuth and vice versa) rejected!
  expect(() => verifyDeviceAuth(engSession, h, { mode: 'pinned', pinnedMldsaPub: mldsaPub })).toThrow(/signature invalid/)
  await expect(verifyEngineAuth(devPinned, h, { mode: 'session', pinnedMldsaPub: mldsaPub })).rejects.toThrow(/signature invalid/)
})

/** In-test `theuth-link-3` responder (`Noise_IKpsk2_25519_AESGCM_SHA256` + ML-KEM-768 + ML-DSA-65). */
async function respondV3(
  responder: {
    priv: CryptoKey
    pub: Uint8Array<ArrayBuffer>
    mlkemPub: Uint8Array<ArrayBuffer>
    mlkemSecret: Uint8Array<ArrayBuffer>
    mldsaPub: Uint8Array<ArrayBuffer>
    mldsaSecret: Uint8Array<ArrayBuffer>
  },
  msg1: Uint8Array<ArrayBuffer>,
  opts: {
    pairingPsk?: Uint8Array<ArrayBuffer>
    replyPayload: Uint8Array<ArrayBuffer>
    ephemeral?: X25519Keypair
    deterministic?: boolean
  },
): Promise<{
  kind: number
  mode?: number
  hello?: Uint8Array<ArrayBuffer>
  rs: Uint8Array<ArrayBuffer>
  msg2: Uint8Array<ArrayBuffer>
  engineAuthCt: Uint8Array<ArrayBuffer>
  handshakeHash: Uint8Array<ArrayBuffer>
  send: CipherState
  recv: CipherState
}> {
  const ss = await SymmetricState.init('Noise_IKpsk2_25519_AESGCM_SHA256')
  await ss.mixHash(await prologueV3(responder.pub, responder.mlkemPub, responder.mldsaPub))
  await ss.mixHash(responder.pub)

  const re = msg1.subarray(0, 32)
  await ss.mixHash(re)
  await ss.mixKey(re)
  await ss.mixKey(await dh(responder.priv, re))
  const rs = await ss.decryptAndHash(msg1.subarray(32, 80))
  await ss.mixKey(await dh(responder.priv, rs))
  const payload1 = await ss.decryptAndHash(msg1.subarray(80))

  const kind = payload1[0]!
  const ct = new Uint8Array(payload1.subarray(1, 1 + MLKEM768_CT_LEN))
  const tail = payload1.subarray(1 + MLKEM768_CT_LEN)
  const mlkemSs = new Uint8Array(ml_kem768.decapsulate(ct, responder.mlkemSecret))

  let psk: Uint8Array<ArrayBuffer>
  let mode: number | undefined
  let hello: Uint8Array<ArrayBuffer> | undefined
  if (kind === LINK3_KIND_SESSION) {
    if (tail.length > 1) throw new Error('invalid v3 session tail')
    mode = tail.length === 0 ? 0 : tail[0]!
    psk = await hkdfSha256(LINK3_SALT, mlkemSs, LINK3_INFO_SESSION)
  } else if (kind === LINK3_KIND_PAIR) {
    if (!opts.pairingPsk) throw new Error('missing pairing PSK')
    hello = tail
    psk = await hkdfSha256(LINK3_SALT, concat(opts.pairingPsk, mlkemSs), LINK3_INFO_PAIR)
  } else {
    throw new Error(`unknown v3 kind: ${kind}`)
  }

  const e = opts.ephemeral ?? (await generateIdentity())
  await ss.mixHash(e.pub)
  await ss.mixKey(e.pub)
  await ss.mixKey(await dh(e.priv, re))
  await ss.mixKey(await dh(e.priv, rs))
  await ss.mixKeyAndHash(psk)
  const msg2 = concat(e.pub, await ss.encryptAndHash(opts.replyPayload))
  const handshakeHash = ss.h
  const [c1, c2] = await ss.split()
  const engineAuthPt = buildEngineAuth(handshakeHash, responder.mldsaSecret, {
    pk: kind === LINK3_KIND_PAIR ? responder.mldsaPub : undefined,
    deterministic: opts.deterministic,
  })
  const engineAuthCt = await c2.encrypt(EMPTY, engineAuthPt)
  return { kind, mode, hello, rs, msg2, engineAuthCt, handshakeHash, send: c2, recv: c1 }
}

test('v3 pair + session + TOFU round trip over final handshakeHash with pipelined record #0 auth and nonce-1 app frames', async () => {
  const device = await generateIdentity()
  const responder = await generateIdentity()
  const pairingPsk = new Uint8Array(32).fill(0x77)
  const respMldsaHash = await sha256(responder.mldsaPub)

  // 1. Pairing round trip (EngineAuth PK_PRESENT=1, DeviceAuth PK_PRESENT=0)
  const pairHello = utf8.encode(
    JSON.stringify({
      name: 'Phone',
      platform: 'ios',
      mlkem_pub: b64url(device.mlkemPub),
      mldsa_pub: b64url(device.mldsaPub),
    }),
  )
  const pairAccept = utf8.encode(JSON.stringify({ name: 'Home Mac' }))
  const pairHs = await handshakeV3Pair({
    s: device,
    rs: responder.pub,
    rsMlkem: responder.mlkemPub,
    rsMldsaHash: respMldsaHash,
    pairingPsk,
    hello: pairHello,
  })
  const pairResp = await respondV3(responder, pairHs.message, { pairingPsk, replyPayload: pairAccept })
  expect(pairResp.kind).toBe(LINK3_KIND_PAIR)
  expect(pairResp.engineAuthCt.length).toBe(5279)

  const pairSession = await pairHs.finish(pairResp.msg2)
  expect(pairSession.payload).toEqual(pairAccept)
  expect(pairSession.handshakeHash).toEqual(pairResp.handshakeHash)

  const verifiedEnginePk = await verifyEngineAuth(
    await pairSession.recv.decrypt(EMPTY, pairResp.engineAuthCt),
    pairSession.handshakeHash,
    { mode: 'pair', expectedMldsaHash: respMldsaHash },
  )
  expect(verifiedEnginePk).toEqual(responder.mldsaPub)

  const devAuthCt = await pairSession.send.encrypt(EMPTY, buildDeviceAuth(pairSession.handshakeHash, device.mldsaSecret))
  expect(devAuthCt.length).toBe(3327)
  const verifiedDevPk = verifyDeviceAuth(
    await pairResp.recv.decrypt(EMPTY, devAuthCt),
    pairResp.handshakeHash,
    { mode: 'pinned', pinnedMldsaPub: device.mldsaPub },
  )
  expect(verifiedDevPk).toEqual(device.mldsaPub)

  // Nonce 1 bidirectional application frames.
  const appReq = utf8.encode('\x01{"jsonrpc":"2.0","id":1,"method":"info"}')
  const appRes = utf8.encode('\x01{"jsonrpc":"2.0","id":1,"result":{"ok":true}}')
  expect(await pairResp.recv.decrypt(EMPTY, await pairSession.send.encrypt(EMPTY, appReq))).toEqual(appReq)
  expect(await pairSession.recv.decrypt(EMPTY, await pairResp.send.encrypt(EMPTY, appRes))).toEqual(appRes)

  // 2. Steady-state session (modes 0, 3, 4) & TOFU upgrade session (need_mldsa_pub: true)
  for (const [mode, tofu] of [
    [0, false],
    [3, false],
    [4, false],
    [0, true],
  ] as const) {
    const hs = await handshakeV3Session({
      s: device,
      rs: responder.pub,
      rsMlkem: responder.mlkemPub,
      rsMldsa: responder.mldsaPub,
      mode,
    })
    expect(hs.message.length).toBe(mode === 0 ? 1185 : 1186)
    const helloJson = utf8.encode(
      JSON.stringify(tofu ? { name: 'Home Mac', version: '3.0', need_mldsa_pub: true } : { name: 'Home Mac', version: '3.0' }),
    )
    const resp = await respondV3(responder, hs.message, { replyPayload: helloJson })
    expect(resp.kind).toBe(LINK3_KIND_SESSION)
    expect(resp.mode).toBe(mode)
    expect(resp.engineAuthCt.length).toBe(3327)

    const session = await hs.finish(resp.msg2)
    expect(session.handshakeHash).toEqual(resp.handshakeHash)
    await verifyEngineAuth(await session.recv.decrypt(EMPTY, resp.engineAuthCt), session.handshakeHash, {
      mode: 'session',
      pinnedMldsaPub: responder.mldsaPub,
    })

    const dAuthPt = buildDeviceAuth(session.handshakeHash, device.mldsaSecret, tofu ? { pk: device.mldsaPub } : undefined)
    const dAuthCt = await session.send.encrypt(EMPTY, dAuthPt)
    expect(dAuthCt.length).toBe(tofu ? 5279 : 3327)
    const devPk = verifyDeviceAuth(
      await resp.recv.decrypt(EMPTY, dAuthCt),
      resp.handshakeHash,
      tofu ? { mode: 'tofu' } : { mode: 'pinned', pinnedMldsaPub: device.mldsaPub },
    )
    expect(devPk).toEqual(device.mldsaPub)

    const c2s = utf8.encode(`v3-ping-${mode}-${tofu}`)
    const s2c = utf8.encode(`v3-pong-${mode}-${tofu}`)
    expect(await resp.recv.decrypt(EMPTY, await session.send.encrypt(EMPTY, c2s))).toEqual(c2s)
    expect(await session.recv.decrypt(EMPTY, await resp.send.encrypt(EMPTY, s2c))).toEqual(s2c)
  }
})
