// Cross-language interop tests (design 241 §4.1, §6.2): verify TypeScript
// (`@noble/post-quantum` ML-KEM-768 + WebCrypto Noise `IKpsk2` + pairing parser)
// matches the Rust-generated deterministic fixture byte-for-byte.
import { createPrivateKey, createPublicKey } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { describe, expect, test } from 'vitest'
import {
  type X25519Keypair,
  b64url,
  importPrivate,
  isValidMlkemPub,
  mlkemKeypairFromSeed,
} from './keys'
import {
  LINK2_INFO_PAIR,
  LINK2_INFO_SESSION,
  LINK2_INFO_UPLINK,
  LINK2_SALT,
  concat,
  handshakeV2Pair,
  handshakeV2Session,
  hkdfSha256,
  prologueV2,
} from './noise'
import { SUBPROTOCOL_V2, parsePairingKey } from './pairing'

type HandshakeVector = {
  msg1: string
  msg2: string
  handshake_hash: string
  init_to_resp_pt: string
  init_to_resp_ct: string
  resp_to_init_pt: string
  resp_to_init_ct: string
}

type Link2Vectors = {
  protocol_v2: string
  resp_x25519_priv: string
  resp_x25519_pub: string
  resp_id: string
  resp_mlkem_seed: string
  resp_mlkem_pub: string
  init_x25519_priv: string
  init_x25519_pub: string
  init_x25519_eph: string
  resp_x25519_eph: string
  m: string
  ct: string
  mlkem_ss: string
  prologue_v2: string
  pairing_psk: string
  pending_id: string
  device_name: string
  device_platform: string
  harness_name: string
  session_version: string
  handshake_psk_session: string
  handshake_psk_pair: string
  handshake_psk_uplink: string
  pairing_string_engine: string
  pairing_string_mesh: string
  pair_hello_json: string
  pair_accept_json: string
  session_hello_json: string
  pair: HandshakeVector
  session_mode0: HandshakeVector
  session_mode3: HandshakeVector
}

const FIXTURE_URL = new URL('../../../../link/tests/fixtures/link2_vectors.json', import.meta.url)
const V: Link2Vectors = JSON.parse(readFileSync(FIXTURE_URL, 'utf8')) as Link2Vectors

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

describe('theuth-link-2 Rust <-> TypeScript deterministic interop', () => {
  test('protocol name, X25519 key derivation, and ML-KEM-768 keygen/encaps/decaps match Rust fixture', async () => {
    expect(SUBPROTOCOL_V2).toBe(V.protocol_v2)

    const respX = await keypairFromRaw(V.resp_x25519_priv)
    expect(toHex(respX.pub)).toBe(V.resp_x25519_pub)
    expect(b64url(respX.pub)).toBe(V.resp_id)

    const initX = await keypairFromRaw(V.init_x25519_priv)
    expect(toHex(initX.pub)).toBe(V.init_x25519_pub)

    const { mlkemPub, mlkemSecret } = mlkemKeypairFromSeed(hex(V.resp_mlkem_seed))
    expect(isValidMlkemPub(mlkemPub)).toBe(true)
    expect(toHex(mlkemPub)).toBe(V.resp_mlkem_pub)

    const { cipherText, sharedSecret } = ml_kem768.encapsulate(mlkemPub, hex(V.m))
    expect(toHex(cipherText)).toBe(V.ct)
    expect(toHex(sharedSecret)).toBe(V.mlkem_ss)

    const decapped = ml_kem768.decapsulate(cipherText, mlkemSecret)
    expect(toHex(decapped)).toBe(V.mlkem_ss)
  })

  test('prologue_v2 and HKDF-SHA256 handshake PSKs (session, pair, uplink) match Rust fixture', async () => {
    const respPub = hex(V.resp_x25519_pub)
    const respMlkemPub = hex(V.resp_mlkem_pub)
    const mlkemSs = hex(V.mlkem_ss)
    const pairingPsk = hex(V.pairing_psk)

    const proFromBytes = await prologueV2(respPub, respMlkemPub)
    expect(toHex(proFromBytes)).toBe(V.prologue_v2)

    const proFromId = await prologueV2(V.resp_id, respMlkemPub)
    expect(toHex(proFromId)).toBe(V.prologue_v2)

    const pskSession = await hkdfSha256(LINK2_SALT, mlkemSs, LINK2_INFO_SESSION)
    expect(toHex(pskSession)).toBe(V.handshake_psk_session)

    const pskPair = await hkdfSha256(LINK2_SALT, concat(pairingPsk, mlkemSs), LINK2_INFO_PAIR)
    expect(toHex(pskPair)).toBe(V.handshake_psk_pair)

    const pskUplink = await hkdfSha256(LINK2_SALT, mlkemSs, LINK2_INFO_UPLINK)
    expect(toHex(pskUplink)).toBe(V.handshake_psk_uplink)
  })

  test('v2 pairing strings (4-part engine and 5-part mesh) parse identically to Rust', () => {
    const engine = parsePairingKey(V.pairing_string_engine)
    expect(engine).not.toBeNull()
    expect(engine!.relayHost).toBe('relay.example')
    expect(engine!.secure).toBe(true)
    expect(toHex(engine!.enginePub)).toBe(V.resp_x25519_pub)
    expect(engine!.engineId).toBe(V.resp_id)
    expect(toHex(engine!.secret)).toBe(V.pairing_psk)
    expect(engine!.name).toBe(V.harness_name)
    expect(engine!.pending).toBeUndefined()
    expect(engine!.mlkemPub).toBeDefined()
    expect(toHex(engine!.mlkemPub!)).toBe(V.resp_mlkem_pub)

    const mesh = parsePairingKey(V.pairing_string_mesh)
    expect(mesh).not.toBeNull()
    expect(mesh!.relayHost).toBe('relay.example')
    expect(mesh!.secure).toBe(true)
    expect(toHex(mesh!.enginePub)).toBe(V.resp_x25519_pub)
    expect(mesh!.engineId).toBe(V.resp_id)
    expect(toHex(mesh!.secret)).toBe(V.pairing_psk)
    expect(mesh!.name).toBe(V.harness_name)
    expect(mesh!.pending).toBe(V.pending_id)
    expect(mesh!.mlkemPub).toBeDefined()
    expect(toHex(mesh!.mlkemPub!)).toBe(V.resp_mlkem_pub)
  })

  test('v2 pairing handshake (IKpsk2) reproduces msg1, decrypts msg2, matches handshake_hash & transport ciphertexts', async () => {
    const initStatic = await keypairFromRaw(V.init_x25519_priv)
    const initEph = await keypairFromRaw(V.init_x25519_eph)

    const hs = await handshakeV2Pair({
      s: initStatic,
      rs: hex(V.resp_x25519_pub),
      rsMlkem: hex(V.resp_mlkem_pub),
      pairingPsk: hex(V.pairing_psk),
      hello: utf8.encode(V.pair_hello_json),
      ephemeral: initEph,
      kemSeed: hex(V.m),
    })

    expect(toHex(hs.message)).toBe(V.pair.msg1)

    const session = await hs.finish(hex(V.pair.msg2))
    expect(text.decode(session.payload)).toBe(V.pair_accept_json)
    expect(toHex(session.handshakeHash)).toBe(V.pair.handshake_hash)

    const ctOut = await session.send.encrypt(EMPTY, hex(V.pair.init_to_resp_pt))
    expect(toHex(ctOut)).toBe(V.pair.init_to_resp_ct)

    const ptIn = await session.recv.decrypt(EMPTY, hex(V.pair.resp_to_init_ct))
    expect(toHex(ptIn)).toBe(V.pair.resp_to_init_pt)
  })

  test('v2 session handshake mode 0 (IKpsk2) reproduces msg1, decrypts msg2, matches handshake_hash & transport ciphertexts', async () => {
    const initStatic = await keypairFromRaw(V.init_x25519_priv)
    const initEph = await keypairFromRaw(V.init_x25519_eph)

    const hs = await handshakeV2Session({
      s: initStatic,
      rs: hex(V.resp_x25519_pub),
      rsMlkem: hex(V.resp_mlkem_pub),
      mode: 0,
      ephemeral: initEph,
      kemSeed: hex(V.m),
    })

    expect(hs.message.length).toBe(1185)
    expect(toHex(hs.message)).toBe(V.session_mode0.msg1)

    const session = await hs.finish(hex(V.session_mode0.msg2))
    expect(text.decode(session.payload)).toBe(V.session_hello_json)
    expect(toHex(session.handshakeHash)).toBe(V.session_mode0.handshake_hash)

    const ctOut = await session.send.encrypt(EMPTY, hex(V.session_mode0.init_to_resp_pt))
    expect(toHex(ctOut)).toBe(V.session_mode0.init_to_resp_ct)

    const ptIn = await session.recv.decrypt(EMPTY, hex(V.session_mode0.resp_to_init_ct))
    expect(toHex(ptIn)).toBe(V.session_mode0.resp_to_init_pt)
  })

  test('v2 session handshake mode 3 (IKpsk2) reproduces msg1, decrypts msg2, matches handshake_hash & transport ciphertexts', async () => {
    const initStatic = await keypairFromRaw(V.init_x25519_priv)
    const initEph = await keypairFromRaw(V.init_x25519_eph)

    const hs = await handshakeV2Session({
      s: initStatic,
      rs: hex(V.resp_x25519_pub),
      rsMlkem: hex(V.resp_mlkem_pub),
      mode: 3,
      ephemeral: initEph,
      kemSeed: hex(V.m),
    })

    expect(hs.message.length).toBe(1186)
    expect(toHex(hs.message)).toBe(V.session_mode3.msg1)

    const session = await hs.finish(hex(V.session_mode3.msg2))
    expect(text.decode(session.payload)).toBe(V.session_hello_json)
    expect(toHex(session.handshakeHash)).toBe(V.session_mode3.handshake_hash)

    const ctOut = await session.send.encrypt(EMPTY, hex(V.session_mode3.init_to_resp_pt))
    expect(toHex(ctOut)).toBe(V.session_mode3.init_to_resp_ct)

    const ptIn = await session.recv.decrypt(EMPTY, hex(V.session_mode3.resp_to_init_ct))
    expect(toHex(ptIn)).toBe(V.session_mode3.resp_to_init_pt)
  })

  test('tampered msg2, wrong kemSeed, or wrong pairing_psk fails Rust msg2 verification', async () => {
    const initStatic = await keypairFromRaw(V.init_x25519_priv)
    const initEph = await keypairFromRaw(V.init_x25519_eph)

    // 1. Tampered msg2 AEAD tag
    const hs1 = await handshakeV2Session({
      s: initStatic,
      rs: hex(V.resp_x25519_pub),
      rsMlkem: hex(V.resp_mlkem_pub),
      mode: 0,
      ephemeral: initEph,
      kemSeed: hex(V.m),
    })
    const badMsg2 = hex(V.session_mode0.msg2)
    badMsg2[badMsg2.length - 1]! ^= 0x01
    await expect(hs1.finish(badMsg2)).rejects.toThrow()

    // 2. Wrong kemSeed (different ML-KEM shared secret -> wrong psk2)
    const badM = hex(V.m)
    badM[0]! ^= 0x01
    const hs2 = await handshakeV2Session({
      s: initStatic,
      rs: hex(V.resp_x25519_pub),
      rsMlkem: hex(V.resp_mlkem_pub),
      mode: 0,
      ephemeral: initEph,
      kemSeed: badM,
    })
    await expect(hs2.finish(hex(V.session_mode0.msg2))).rejects.toThrow()

    // 3. Wrong pairing_psk
    const badPsk = hex(V.pairing_psk)
    badPsk[0]! ^= 0x01
    const hs3 = await handshakeV2Pair({
      s: initStatic,
      rs: hex(V.resp_x25519_pub),
      rsMlkem: hex(V.resp_mlkem_pub),
      pairingPsk: badPsk,
      hello: utf8.encode(V.pair_hello_json),
      ephemeral: initEph,
      kemSeed: hex(V.m),
    })
    await expect(hs3.finish(hex(V.pair.msg2))).rejects.toThrow()
  })
})
