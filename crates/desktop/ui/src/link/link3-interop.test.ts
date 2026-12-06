// Cross-language interop tests (design 241 §3, §4.2): verify TypeScript
// (`@noble/post-quantum` ML-KEM-768 + ML-DSA-65 + WebCrypto Noise `IKpsk2` + `#3.` pairing parser)
// matches the Rust-generated deterministic fixture (`crates/link/tests/fixtures/link3_vectors.json`)
// byte-for-byte. Skips cleanly when the fixture has not been merged from Lane 1 yet.
import { createPrivateKey, createPublicKey } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { describe, expect, test } from 'vitest'
import {
  MLDSA65_PK_LEN,
  type X25519Keypair,
  b64url,
  importPrivate,
  isValidMldsaPub,
  isValidMlkemPub,
  mldsaKeypairFromSeed,
  mlkemKeypairFromSeed,
} from './keys'
import {
  AUTH_FLAG_PK,
  LINK3_INFO_PAIR,
  LINK3_INFO_SESSION,
  LINK3_SALT,
  buildDeviceAuth,
  concat,
  decodeEngineAuth,
  handshakeV3Pair,
  handshakeV3Session,
  hkdfSha256,
  prologueV3,
  prologueV3FromHash,
  sha256,
  verifyDeviceAuth,
  verifyEngineAuth,
} from './noise'
import { SUBPROTOCOL_V3, parsePairingKey } from './pairing'

type HandshakeVectorV3 = {
  msg1: string
  msg2: string
  handshake_hash: string
  engine_auth_pt: string
  engine_auth_ct: string
  device_auth_pt: string
  device_auth_ct: string
  init_to_resp_pt: string
  init_to_resp_ct: string
  resp_to_init_pt: string
  resp_to_init_ct: string
}

type Link3Vectors = {
  protocol_v3?: string
  resp_x25519_priv: string
  resp_x25519_pub: string
  resp_id: string
  resp_mlkem_seed: string
  resp_mlkem_pub: string
  resp_mldsa_seed: string
  resp_mldsa_pub: string
  resp_mldsa_hash: string
  init_x25519_priv: string
  init_x25519_pub: string
  init_mlkem_seed?: string
  init_mlkem_pub?: string
  init_mldsa_seed: string
  init_mldsa_pub: string
  init_x25519_eph: string
  resp_x25519_eph: string
  m: string
  ct: string
  mlkem_ss: string
  prologue_v3: string
  pairing_psk: string
  pending_id: string
  device_name: string
  device_platform: string
  harness_name: string
  session_version: string
  handshake_psk_session: string
  handshake_psk_pair: string
  pairing_string_engine: string
  pairing_string_mesh: string
  pair_hello_json: string
  pair_accept_json: string
  session_hello_json: string
  session_hello_tofu_json?: string
  pair: HandshakeVectorV3
  session_mode0: HandshakeVectorV3
  session_mode3: HandshakeVectorV3
  session_tofu_upgrade: HandshakeVectorV3
}

const FIXTURE_URL = new URL('../../../../link/tests/fixtures/link3_vectors.json', import.meta.url)
const HAS_FIXTURE = existsSync(FIXTURE_URL)
const V: Link3Vectors | null = HAS_FIXTURE ? (JSON.parse(readFileSync(FIXTURE_URL, 'utf8')) as Link3Vectors) : null

const hex = (s: string): Uint8Array<ArrayBuffer> => Uint8Array.from(Buffer.from(s, 'hex'))
const toHex = (b: Uint8Array): string => Buffer.from(b).toString('hex')
const utf8 = new TextEncoder()
const text = new TextDecoder()
const EMPTY = new Uint8Array(0)

async function keypairFromRaw(rawHex: string): Promise<X25519Keypair> {
  const priv = await importPrivate(hex(rawHex))
  const der = Buffer.concat([Buffer.from('302e020100300506032b656e04220420', 'hex'), Buffer.from(rawHex, 'hex')])
  const pub = createPublicKey(createPrivateKey({ key: der, format: 'der', type: 'pkcs8' })).export({ type: 'spki', format: 'der' })
  return { priv, pub: Uint8Array.from(pub.subarray(-32)) }
}

describe.skipIf(!HAS_FIXTURE)('theuth-link-3 Rust <-> TypeScript deterministic interop', () => {
  const vec = (): Link3Vectors => {
    if (!V) throw new Error('link3_vectors.json fixture missing')
    return V
  }

  test('protocol name, X25519, ML-KEM-768, and ML-DSA-65 key derivation match Rust fixture', async () => {
    const v = vec()
    expect(SUBPROTOCOL_V3).toBe(v.protocol_v3 ?? 'theuth-link-3')

    const respX = await keypairFromRaw(v.resp_x25519_priv)
    expect(toHex(respX.pub)).toBe(v.resp_x25519_pub)
    expect(b64url(respX.pub)).toBe(v.resp_id)

    const initX = await keypairFromRaw(v.init_x25519_priv)
    expect(toHex(initX.pub)).toBe(v.init_x25519_pub)

    const { mlkemPub, mlkemSecret } = mlkemKeypairFromSeed(hex(v.resp_mlkem_seed))
    expect(isValidMlkemPub(mlkemPub)).toBe(true)
    expect(toHex(mlkemPub)).toBe(v.resp_mlkem_pub)

    if (v.init_mlkem_seed && v.init_mlkem_pub) {
      const initKem = mlkemKeypairFromSeed(hex(v.init_mlkem_seed))
      expect(toHex(initKem.mlkemPub)).toBe(v.init_mlkem_pub)
    }

    const { cipherText, sharedSecret } = ml_kem768.encapsulate(mlkemPub, hex(v.m))
    expect(toHex(cipherText)).toBe(v.ct)
    expect(toHex(sharedSecret)).toBe(v.mlkem_ss)
    expect(toHex(ml_kem768.decapsulate(cipherText, mlkemSecret))).toBe(v.mlkem_ss)

    const respDsa = mldsaKeypairFromSeed(hex(v.resp_mldsa_seed))
    expect(respDsa.mldsaPub.length).toBe(MLDSA65_PK_LEN)
    expect(isValidMldsaPub(respDsa.mldsaPub)).toBe(true)
    expect(toHex(respDsa.mldsaPub)).toBe(v.resp_mldsa_pub)
    expect(toHex(await sha256(respDsa.mldsaPub))).toBe(v.resp_mldsa_hash)

    const initDsa = mldsaKeypairFromSeed(hex(v.init_mldsa_seed))
    expect(initDsa.mldsaPub.length).toBe(MLDSA65_PK_LEN)
    expect(toHex(initDsa.mldsaPub)).toBe(v.init_mldsa_pub)
  })

  test('prologue_v3 (120 B) and HKDF-SHA256 handshake PSKs (session, pair) match Rust fixture', async () => {
    const v = vec()
    const respPub = hex(v.resp_x25519_pub)
    const respMlkemPub = hex(v.resp_mlkem_pub)
    const respMldsaPub = hex(v.resp_mldsa_pub)
    const respMldsaHash = hex(v.resp_mldsa_hash)
    const mlkemSs = hex(v.mlkem_ss)
    const pairingPsk = hex(v.pairing_psk)

    const proFromPub = await prologueV3(respPub, respMlkemPub, respMldsaPub)
    expect(proFromPub.length).toBe(120)
    expect(toHex(proFromPub)).toBe(v.prologue_v3)

    const proFromId = await prologueV3(v.resp_id, respMlkemPub, respMldsaPub)
    expect(toHex(proFromId)).toBe(v.prologue_v3)

    const proFromHash = await prologueV3FromHash(respPub, respMlkemPub, respMldsaHash)
    expect(toHex(proFromHash)).toBe(v.prologue_v3)

    const pskSession = await hkdfSha256(LINK3_SALT, mlkemSs, LINK3_INFO_SESSION)
    expect(toHex(pskSession)).toBe(v.handshake_psk_session)

    const pskPair = await hkdfSha256(LINK3_SALT, concat(pairingPsk, mlkemSs), LINK3_INFO_PAIR)
    expect(toHex(pskPair)).toBe(v.handshake_psk_pair)
  })

  test('v3 pairing strings (5-part engine and 6-part mesh) parse identically to Rust', () => {
    const v = vec()
    const engine = parsePairingKey(v.pairing_string_engine)
    expect(engine).not.toBeNull()
    expect(engine!.relayHost).toBe('relay.example')
    expect(engine!.secure).toBe(true)
    expect(toHex(engine!.enginePub)).toBe(v.resp_x25519_pub)
    expect(engine!.engineId).toBe(v.resp_id)
    expect(toHex(engine!.secret)).toBe(v.pairing_psk)
    expect(engine!.name).toBe(v.harness_name)
    expect(engine!.pending).toBeUndefined()
    expect(engine!.mlkemPub).toBeDefined()
    expect(toHex(engine!.mlkemPub!)).toBe(v.resp_mlkem_pub)
    expect(engine!.mldsaHash).toBeDefined()
    expect(toHex(engine!.mldsaHash!)).toBe(v.resp_mldsa_hash)

    const mesh = parsePairingKey(v.pairing_string_mesh)
    expect(mesh).not.toBeNull()
    expect(mesh!.relayHost).toBe('relay.example')
    expect(mesh!.secure).toBe(true)
    expect(toHex(mesh!.enginePub)).toBe(v.resp_x25519_pub)
    expect(mesh!.engineId).toBe(v.resp_id)
    expect(toHex(mesh!.secret)).toBe(v.pairing_psk)
    expect(mesh!.name).toBe(v.harness_name)
    expect(mesh!.pending).toBe(v.pending_id)
    expect(mesh!.mlkemPub).toBeDefined()
    expect(toHex(mesh!.mlkemPub!)).toBe(v.resp_mlkem_pub)
    expect(mesh!.mldsaHash).toBeDefined()
    expect(toHex(mesh!.mldsaHash!)).toBe(v.resp_mldsa_hash)
  })

  test('v3 pair vector reproduces msg1, verifies EngineAuth (PK_PRESENT=1), produces DeviceAuth (PK_PRESENT=0) & nonce-1 ciphertexts', async () => {
    const v = vec()
    const initStatic = await keypairFromRaw(v.init_x25519_priv)
    const initEph = await keypairFromRaw(v.init_x25519_eph)
    const initDsa = mldsaKeypairFromSeed(hex(v.init_mldsa_seed))

    const hs = await handshakeV3Pair({
      s: initStatic,
      rs: hex(v.resp_x25519_pub),
      rsMlkem: hex(v.resp_mlkem_pub),
      rsMldsaHash: hex(v.resp_mldsa_hash),
      pairingPsk: hex(v.pairing_psk),
      hello: utf8.encode(v.pair_hello_json),
      ephemeral: initEph,
      kemSeed: hex(v.m),
    })

    expect(toHex(hs.message)).toBe(v.pair.msg1)

    const session = await hs.finish(hex(v.pair.msg2))
    expect(text.decode(session.payload)).toBe(v.pair_accept_json)
    expect(toHex(session.handshakeHash)).toBe(v.pair.handshake_hash)

    // Responder Transport Record #0 (nonce 0): EngineAuth (PK_PRESENT=1)
    const engineAuthPt = await session.recv.decrypt(EMPTY, hex(v.pair.engine_auth_ct))
    expect(toHex(engineAuthPt)).toBe(v.pair.engine_auth_pt)
    const verifiedRespPk = await verifyEngineAuth(engineAuthPt, session.handshakeHash, {
      mode: 'pair',
      expectedMldsaHash: hex(v.resp_mldsa_hash),
    })
    expect(toHex(verifiedRespPk)).toBe(v.resp_mldsa_pub)

    // Initiator Transport Record #0 (nonce 0): DeviceAuth (PK_PRESENT=0, deterministic)
    const deviceAuthPt = buildDeviceAuth(session.handshakeHash, initDsa.mldsaSecret, { deterministic: true })
    expect(toHex(deviceAuthPt)).toBe(v.pair.device_auth_pt)
    const deviceAuthCt = await session.send.encrypt(EMPTY, deviceAuthPt)
    expect(toHex(deviceAuthCt)).toBe(v.pair.device_auth_ct)

    // Nonce-1 bidirectional application transport
    const ctOut = await session.send.encrypt(EMPTY, hex(v.pair.init_to_resp_pt))
    expect(toHex(ctOut)).toBe(v.pair.init_to_resp_ct)
    const ptIn = await session.recv.decrypt(EMPTY, hex(v.pair.resp_to_init_ct))
    expect(toHex(ptIn)).toBe(v.pair.resp_to_init_pt)
  })

  for (const [label, mode, key] of [
    ['session_mode0', 0, 'session_mode0'] as const,
    ['session_mode3', 3, 'session_mode3'] as const,
    ['session_tofu_upgrade', 0, 'session_tofu_upgrade'] as const,
  ]) {
    test(`v3 ${label} vector reproduces msg1, verifies EngineAuth, produces DeviceAuth & nonce-1 ciphertexts`, async () => {
      const v = vec()
      const sv = v[key]
      const initStatic = await keypairFromRaw(v.init_x25519_priv)
      const initEph = await keypairFromRaw(v.init_x25519_eph)
      const initDsa = mldsaKeypairFromSeed(hex(v.init_mldsa_seed))

      const hs = await handshakeV3Session({
        s: initStatic,
        rs: hex(v.resp_x25519_pub),
        rsMlkem: hex(v.resp_mlkem_pub),
        rsMldsa: hex(v.resp_mldsa_pub),
        mode,
        ephemeral: initEph,
        kemSeed: hex(v.m),
      })

      expect(hs.message.length).toBe(mode === 0 ? 1185 : 1186)
      expect(toHex(hs.message)).toBe(sv.msg1)

      const session = await hs.finish(hex(sv.msg2))
      if (key === 'session_tofu_upgrade') {
        const parsedHello = JSON.parse(text.decode(session.payload)) as { need_mldsa_pub?: boolean }
        expect(parsedHello.need_mldsa_pub).toBe(true)
        if (v.session_hello_tofu_json) expect(text.decode(session.payload)).toBe(v.session_hello_tofu_json)
      } else {
        expect(text.decode(session.payload)).toBe(v.session_hello_json)
      }
      expect(toHex(session.handshakeHash)).toBe(sv.handshake_hash)

      // Responder Transport Record #0 (nonce 0): EngineAuth (PK_PRESENT=0)
      const engineAuthPt = await session.recv.decrypt(EMPTY, hex(sv.engine_auth_ct))
      expect(toHex(engineAuthPt)).toBe(sv.engine_auth_pt)
      const verifiedRespPk = await verifyEngineAuth(engineAuthPt, session.handshakeHash, {
        mode: 'session',
        pinnedMldsaPub: hex(v.resp_mldsa_pub),
      })
      expect(toHex(verifiedRespPk)).toBe(v.resp_mldsa_pub)

      // Initiator Transport Record #0 (nonce 0): DeviceAuth (TOFU sets PK_PRESENT=1)
      const isTofu = key === 'session_tofu_upgrade'
      const deviceAuthPt = buildDeviceAuth(session.handshakeHash, initDsa.mldsaSecret, {
        pk: isTofu ? initDsa.mldsaPub : undefined,
        deterministic: true,
      })
      expect(toHex(deviceAuthPt)).toBe(sv.device_auth_pt)
      const deviceAuthCt = await session.send.encrypt(EMPTY, deviceAuthPt)
      expect(toHex(deviceAuthCt)).toBe(sv.device_auth_ct)

      // Nonce-1 bidirectional application transport
      const ctOut = await session.send.encrypt(EMPTY, hex(sv.init_to_resp_pt))
      expect(toHex(ctOut)).toBe(sv.init_to_resp_ct)
      const ptIn = await session.recv.decrypt(EMPTY, hex(sv.resp_to_init_ct))
      expect(toHex(ptIn)).toBe(sv.resp_to_init_pt)
    })
  }

  test('negative checks against Rust vectors: 1-bit flip, wrong hash, wrong PK_PRESENT, reserved flag bit, cross-tag replay', async () => {
    const v = vec()
    const pairH = hex(v.pair.handshake_hash)
    const pairEngineAuth = hex(v.pair.engine_auth_pt)
    const sessH = hex(v.session_mode0.handshake_hash)
    const sessEngineAuth = hex(v.session_mode0.engine_auth_pt)
    const sessDeviceAuth = hex(v.session_mode0.device_auth_pt)
    const respMldsaPub = hex(v.resp_mldsa_pub)
    const respMldsaHash = hex(v.resp_mldsa_hash)

    // 1. 1-bit flip in engine_mldsa_sig
    const flipped = new Uint8Array(sessEngineAuth)
    flipped[flipped.length - 1]! ^= 0x01
    await expect(
      verifyEngineAuth(flipped, sessH, { mode: 'session', pinnedMldsaPub: respMldsaPub }),
    ).rejects.toThrow(/signature invalid/)

    // 2. Wrong mldsa_hash on pairing
    const wrongHash = new Uint8Array(respMldsaHash)
    wrongHash[0]! ^= 0x01
    await expect(
      verifyEngineAuth(pairEngineAuth, pairH, { mode: 'pair', expectedMldsaHash: wrongHash }),
    ).rejects.toThrow(/hash mismatch/)

    // 3. Wrong PK_PRESENT flag (session frame passed to pair, pair frame passed to session)
    await expect(
      verifyEngineAuth(sessEngineAuth, sessH, { mode: 'pair', expectedMldsaHash: respMldsaHash }),
    ).rejects.toThrow(/PK_PRESENT/)
    await expect(
      verifyEngineAuth(pairEngineAuth, pairH, { mode: 'session', pinnedMldsaPub: respMldsaPub }),
    ).rejects.toThrow(/PK_PRESENT/)

    // 4. Reserved flag bit set (bits 1..7)
    for (const bit of [0x02, 0x04, 0x80]) {
      const reserved = new Uint8Array(sessEngineAuth)
      reserved[1] = bit
      expect(() => decodeEngineAuth(reserved)).toThrow(/reserved/)
      const reservedWithPk = new Uint8Array(pairEngineAuth)
      reservedWithPk[1] = AUTH_FLAG_PK | bit
      expect(() => decodeEngineAuth(reservedWithPk)).toThrow(/reserved/)
    }

    // 5. Cross-tag replay of engine_sig as device_sig (and device_sig as engine_sig)
    expect(() =>
      verifyDeviceAuth(sessEngineAuth, sessH, { mode: 'pinned', pinnedMldsaPub: respMldsaPub }),
    ).toThrow(/signature invalid/)
    await expect(
      verifyEngineAuth(sessDeviceAuth, sessH, { mode: 'session', pinnedMldsaPub: hex(v.init_mldsa_pub) }),
    ).rejects.toThrow(/signature invalid/)
  })
})
