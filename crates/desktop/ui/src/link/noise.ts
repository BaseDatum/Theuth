// Noise Protocol (revision 34) initiator for `Noise_IK_25519_AESGCM_SHA256`
// and `Noise_IKpsk2_25519_AESGCM_SHA256` (link-1 and link-2 hybrid ML-KEM-768,
// design 241 §4.1) on WebCrypto + pure-JS `@noble/post-quantum`.
// Every DH is `deriveBits(X25519)`, so private keys stay inside `CryptoKey`s;
// cipher keys are imported non-extractable.

import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { MLKEM768_PK_LEN, type X25519Keypair, b64url, generateX25519, isValidMlkemPub } from './keys'

const subtle = globalThis.crypto.subtle
const utf8 = new TextEncoder()
const HASHLEN = 32
const TAG = 16
/** A Noise message is at most 65 535 bytes. */
export const NOISE_MAX = 65_535
/** Largest plaintext one transport message carries. */
export const NOISE_MAX_PLAINTEXT = NOISE_MAX - TAG
const EMPTY = new Uint8Array(0)

/** `theuth-link-2` HKDF salt & domain-separation info strings and msg1 kind bytes (241 §4.1). */
export const LINK2_SALT: Uint8Array<ArrayBuffer> = utf8.encode('theuth-link-2')
export const LINK2_INFO_PAIR: Uint8Array<ArrayBuffer> = utf8.encode('pair')
export const LINK2_INFO_SESSION: Uint8Array<ArrayBuffer> = utf8.encode('session')
export const LINK2_INFO_UPLINK: Uint8Array<ArrayBuffer> = utf8.encode('uplink')
export const LINK2_KIND_SESSION = 0x01
export const LINK2_KIND_PAIR = 0x02

/** `left ‖ right`. */
export function concat(...parts: Uint8Array<ArrayBuffer>[]): Uint8Array<ArrayBuffer> {
  let n = 0
  for (const p of parts) n += p.length
  const out = new Uint8Array(n)
  let at = 0
  for (const p of parts) {
    out.set(p, at)
    at += p.length
  }
  return out
}

/** `X25519(priv, pub)` → 32 bytes. */
export async function dh(priv: CryptoKey, pub: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
  const pk = await subtle.importKey('raw', pub, { name: 'X25519' }, true, [])
  return new Uint8Array(await subtle.deriveBits({ name: 'X25519', public: pk }, priv, 256))
}

async function hmac(key: Uint8Array<ArrayBuffer>, data: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
  const k = await subtle.importKey('raw', key, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign'])
  return new Uint8Array(await subtle.sign('HMAC', k, data))
}

/**
 * RFC 5869 HKDF-SHA256 returning 32 bytes (`L = 32`), implemented over WebCrypto
 * HMAC-SHA256 to avoid WebKit `importKey('raw', …, 'HKDF')` edge cases (241 §3.2, §5.4).
 */
export async function hkdfSha256(
  salt: Uint8Array<ArrayBuffer>,
  ikm: Uint8Array<ArrayBuffer>,
  info: Uint8Array<ArrayBuffer>,
): Promise<Uint8Array<ArrayBuffer>> {
  const effectiveSalt = salt.length === 0 ? new Uint8Array(HASHLEN) : salt
  const prk = await hmac(effectiveSalt, ikm)
  return hmac(prk, concat(info, Uint8Array.of(1)))
}

/**
 * Noise `HKDF(ck, ikm, 3)` = RFC 5869 with `salt = ck`, `info = ""`, written
 * with HMAC rather than `deriveBits(HKDF)`: `Split()` calls it with an empty
 * `ikm`, and a zero-length HKDF key import is not portable across WebKit versions.
 * Always yields three outputs; callers needing two ignore the last (same bytes as `n = 2`).
 */
async function hkdf(ck: Uint8Array<ArrayBuffer>, ikm: Uint8Array<ArrayBuffer>): Promise<[Uint8Array<ArrayBuffer>, Uint8Array<ArrayBuffer>, Uint8Array<ArrayBuffer>]> {
  const temp = await hmac(ck, ikm)
  const o1 = await hmac(temp, Uint8Array.of(1))
  const o2 = await hmac(temp, concat(o1, Uint8Array.of(2)))
  const o3 = await hmac(temp, concat(o2, Uint8Array.of(3)))
  return [o1, o2, o3]
}

/** AES-GCM under one key with Noise's u64 nonce; `additionalData` is the caller's. */
export class CipherState {
  #key: CryptoKey | null = null
  #n = 0n

  /** `InitializeKey(k)`; `k` is imported non-extractable and dropped. */
  async init(k: Uint8Array<ArrayBuffer>): Promise<void> {
    this.#key = await subtle.importKey('raw', k, { name: 'AES-GCM' }, false, ['encrypt', 'decrypt'])
    this.#n = 0n
  }

  /** `HasKey()`. */
  get hasKey(): boolean {
    return this.#key !== null
  }

  #nonce(): Uint8Array<ArrayBuffer> {
    if (this.#n >= 0xffff_ffff_ffff_ffffn) throw new Error('noise: nonce exhausted')
    const iv = new Uint8Array(12)
    new DataView(iv.buffer).setBigUint64(4, this.#n++, false)
    return iv
  }

  /** `EncryptWithAd(ad, plaintext)`; without a key the plaintext is returned as is. */
  async encrypt(ad: Uint8Array<ArrayBuffer>, plaintext: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
    if (!this.#key) return plaintext
    if (plaintext.length > NOISE_MAX_PLAINTEXT) throw new Error('noise: plaintext too long')
    const ct = await subtle.encrypt({ name: 'AES-GCM', iv: this.#nonce(), additionalData: ad, tagLength: 128 }, this.#key, plaintext)
    return new Uint8Array(ct)
  }

  /** `DecryptWithAd(ad, ciphertext)`; throws on a bad tag (the nonce still advances, per spec the state is then unusable). */
  async decrypt(ad: Uint8Array<ArrayBuffer>, ciphertext: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
    if (!this.#key) return ciphertext
    if (ciphertext.length > NOISE_MAX) throw new Error('noise: ciphertext too long')
    const pt = await subtle.decrypt({ name: 'AES-GCM', iv: this.#nonce(), additionalData: ad, tagLength: 128 }, this.#key, ciphertext)
    return new Uint8Array(pt)
  }
}

/** `SymmetricState`: chaining key, handshake hash and the handshake cipher. */
export class SymmetricState {
  ck!: Uint8Array<ArrayBuffer>
  h!: Uint8Array<ArrayBuffer>
  readonly cs = new CipherState()

  /** `InitializeSymmetric(protocol_name)`. */
  static async init(protocolName: string): Promise<SymmetricState> {
    const s = new SymmetricState()
    const name = new TextEncoder().encode(protocolName)
    if (name.length <= HASHLEN) {
      s.h = new Uint8Array(HASHLEN)
      s.h.set(name)
    } else s.h = new Uint8Array(await subtle.digest('SHA-256', name))
    s.ck = s.h
    return s
  }

  async mixKey(ikm: Uint8Array<ArrayBuffer>): Promise<void> {
    const [ck, k] = await hkdf(this.ck, ikm)
    this.ck = ck
    await this.cs.init(k)
  }

  async mixHash(data: Uint8Array<ArrayBuffer>): Promise<void> {
    this.h = new Uint8Array(await subtle.digest('SHA-256', concat(this.h, data)))
  }

  async mixKeyAndHash(ikm: Uint8Array<ArrayBuffer>): Promise<void> {
    const [ck, th, k] = await hkdf(this.ck, ikm)
    this.ck = ck
    await this.mixHash(th)
    await this.cs.init(k)
  }

  async encryptAndHash(plaintext: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
    const ct = await this.cs.encrypt(this.h, plaintext)
    await this.mixHash(ct)
    return ct
  }

  async decryptAndHash(ciphertext: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
    const pt = await this.cs.decrypt(this.h, ciphertext)
    await this.mixHash(ciphertext)
    return pt
  }

  /** `Split()` → `(c1, c2)`: the initiator sends with `c1`, receives with `c2`. */
  async split(): Promise<[CipherState, CipherState]> {
    const [k1, k2] = await hkdf(this.ck, EMPTY)
    const c1 = new CipherState()
    const c2 = new CipherState()
    await c1.init(k1)
    await c2.init(k2)
    return [c1, c2]
  }
}

/** The transport keys once both handshake messages are processed, plus msg2's decrypted payload. */
export type Session = { send: CipherState; recv: CipherState; payload: Uint8Array<ArrayBuffer>; handshakeHash: Uint8Array<ArrayBuffer> }

/** Inputs shared by both patterns. `ephemeral` is a test seam; production generates one per handshake. */
export type HandshakeInput = {
  /** Our static keypair. */
  s: X25519Keypair
  /** The responder's static public key (32 bytes). */
  rs: Uint8Array<ArrayBuffer>
  prologue: Uint8Array<ArrayBuffer>
  /** Payload of message 1. */
  payload?: Uint8Array<ArrayBuffer>
  ephemeral?: X25519Keypair
}

/** Half-done handshake: message 1 is built, `finish` consumes message 2. */
export type Initiator = { message: Uint8Array<ArrayBuffer>; finish(msg2: Uint8Array<ArrayBuffer>): Promise<Session> }

/**
 * `-> e, es, s, ss` then `<- e, ee, se [, psk]` from the initiator's side.
 * `psk` present selects `IKpsk2`; the pre-message `<- s` is `rs`.
 */
async function ik(input: HandshakeInput, psk?: Uint8Array<ArrayBuffer>): Promise<Initiator> {
  const ss = await SymmetricState.init(psk ? 'Noise_IKpsk2_25519_AESGCM_SHA256' : 'Noise_IK_25519_AESGCM_SHA256')
  await ss.mixHash(input.prologue)
  await ss.mixHash(input.rs)
  const e = input.ephemeral ?? (await generateX25519())
  // -> e
  await ss.mixHash(e.pub)
  if (psk) await ss.mixKey(e.pub)
  // es
  await ss.mixKey(await dh(e.priv, input.rs))
  // s
  const encS = await ss.encryptAndHash(input.s.pub)
  // ss
  await ss.mixKey(await dh(input.s.priv, input.rs))
  const message = concat(e.pub, encS, await ss.encryptAndHash(input.payload ?? EMPTY))
  if (message.length > NOISE_MAX) throw new Error('noise: message too long')
  return {
    message,
    async finish(msg2) {
      if (msg2.length < HASHLEN + TAG) throw new Error('noise: short message')
      const re = msg2.subarray(0, HASHLEN)
      // <- e
      await ss.mixHash(re)
      if (psk) await ss.mixKey(re)
      // ee
      await ss.mixKey(await dh(e.priv, re))
      // se (initiator: DH(s, re))
      await ss.mixKey(await dh(input.s.priv, re))
      if (psk) await ss.mixKeyAndHash(psk)
      const payload = await ss.decryptAndHash(msg2.subarray(HASHLEN))
      const [send, recv] = await ss.split()
      return { send, recv, payload, handshakeHash: ss.h }
    },
  }
}

/** `Noise_IK_25519_AESGCM_SHA256` initiator (session, 31 §4.3). */
export const handshakeIK = (input: HandshakeInput): Promise<Initiator> => ik(input)

/** `Noise_IKpsk2_25519_AESGCM_SHA256` initiator (pairing, 31 §4.3); `psk` is the 32-byte pairing secret. */
export const handshakeIKpsk2 = (input: HandshakeInput, psk: Uint8Array<ArrayBuffer>): Promise<Initiator> => ik(input, psk)

/** `"theuth-link-1" ‖ engine id` (ASCII). */
export const prologue = (engineId: string): Uint8Array<ArrayBuffer> => utf8.encode(`theuth-link-1${engineId}`)

/**
 * `theuth-link-2` 88-byte prologue (241 §4.1):
 * `utf8("theuth-link-2") (13B) ‖ utf8(base64url_nopad(x25519_pub)) (43B) ‖ SHA-256(mlkem_pub) (32B)`.
 */
export async function prologueV2(
  engineX25519Pub: Uint8Array<ArrayBuffer> | string,
  engineMlkemPub: Uint8Array<ArrayBuffer>,
): Promise<Uint8Array<ArrayBuffer>> {
  if (typeof engineX25519Pub === 'string') {
    if (engineX25519Pub.length !== 43) {
      throw new Error('noise: invalid X25519 public key id length')
    }
  } else if (engineX25519Pub.length !== 32) {
    throw new Error('noise: invalid X25519 public key length')
  }
  if (engineMlkemPub.length !== MLKEM768_PK_LEN) {
    throw new Error('noise: invalid ML-KEM-768 public key length')
  }
  const id = typeof engineX25519Pub === 'string' ? engineX25519Pub : b64url(engineX25519Pub)
  const prefix = utf8.encode(`theuth-link-2${id}`)
  const mlkemHash = new Uint8Array(await subtle.digest('SHA-256', engineMlkemPub))
  return concat(prefix, mlkemHash)
}

/** Inputs for a `theuth-link-2` session handshake (`Noise_IKpsk2_25519_AESGCM_SHA256`, 241 §3.3 B). */
export type V2SessionInput = {
  /** Our static X25519 keypair. */
  s: X25519Keypair
  /** Responder's static X25519 public key (32 bytes). */
  rs: Uint8Array<ArrayBuffer>
  /** Responder's static ML-KEM-768 encapsulation key (1,184 bytes). */
  rsMlkem: Uint8Array<ArrayBuffer>
  /** Session mode: 0 (RPC, omitted on wire), 1 (ACP), 2 (guest), 3 (desktop), 4 (window). */
  mode?: number
  /** Test seam: fixed X25519 ephemeral keypair. */
  ephemeral?: X25519Keypair
  /** Test seam: fixed 32-byte ML-KEM-768 encapsulation randomness `m`. */
  kemSeed?: Uint8Array<ArrayBuffer>
}

/** Inputs for a `theuth-link-2` pairing handshake (`Noise_IKpsk2_25519_AESGCM_SHA256`, 241 §3.3 A). */
export type V2PairInput = {
  /** Our static X25519 keypair. */
  s: X25519Keypair
  /** Responder's static X25519 public key (32 bytes). */
  rs: Uint8Array<ArrayBuffer>
  /** Responder's static ML-KEM-768 encapsulation key (1,184 bytes). */
  rsMlkem: Uint8Array<ArrayBuffer>
  /** 32-byte one-time pairing secret. */
  pairingPsk: Uint8Array<ArrayBuffer>
  /** UTF-8 encoded JSON `PairHello`. */
  hello: Uint8Array<ArrayBuffer>
  /** Test seam: fixed X25519 ephemeral keypair. */
  ephemeral?: X25519Keypair
  /** Test seam: fixed 32-byte ML-KEM-768 encapsulation randomness `m`. */
  kemSeed?: Uint8Array<ArrayBuffer>
}

function encapsulate(rsMlkem: Uint8Array<ArrayBuffer>, kemSeed?: Uint8Array<ArrayBuffer>): {
  ct: Uint8Array<ArrayBuffer>
  ss: Uint8Array<ArrayBuffer>
} {
  if (!isValidMlkemPub(rsMlkem)) throw new Error('noise: invalid ML-KEM-768 public key')
  const { cipherText, sharedSecret } = ml_kem768.encapsulate(rsMlkem, kemSeed)
  const ct = new Uint8Array(cipherText.byteLength)
  ct.set(cipherText)
  const ss = new Uint8Array(sharedSecret.byteLength)
  ss.set(sharedSecret)
  return { ct, ss }
}

/**
 * `theuth-link-2` session initiator (`Noise_IKpsk2_25519_AESGCM_SHA256`, 241 §3.3 B, §4.1):
 * `payload1 = 0x01 ‖ ct[1088] ‖ ([] if mode == 0 else [mode])`,
 * `psk = HKDF-SHA256("theuth-link-2", mlkem_ss, "session")`.
 */
export async function handshakeV2Session(input: V2SessionInput): Promise<Initiator> {
  const mode = input.mode ?? 0
  if (!Number.isInteger(mode) || mode < 0 || mode > 255) throw new Error('noise: invalid session mode')
  const { ct, ss } = encapsulate(input.rsMlkem, input.kemSeed)
  const psk = await hkdfSha256(LINK2_SALT, ss, LINK2_INFO_SESSION)
  const pro = await prologueV2(input.rs, input.rsMlkem)
  const payload = mode === 0 ? concat(Uint8Array.of(LINK2_KIND_SESSION), ct) : concat(Uint8Array.of(LINK2_KIND_SESSION), ct, Uint8Array.of(mode))
  return handshakeIKpsk2({ s: input.s, rs: input.rs, prologue: pro, payload, ephemeral: input.ephemeral }, psk)
}

/**
 * `theuth-link-2` pairing initiator (`Noise_IKpsk2_25519_AESGCM_SHA256`, 241 §3.3 A, §4.1):
 * `payload1 = 0x02 ‖ ct[1088] ‖ UTF8(JSON(PairHello))`,
 * `psk = HKDF-SHA256("theuth-link-2", pairing_psk ‖ mlkem_ss, "pair")`.
 */
export async function handshakeV2Pair(input: V2PairInput): Promise<Initiator> {
  if (input.pairingPsk.length !== 32) throw new Error('noise: invalid pairing PSK length')
  const { ct, ss } = encapsulate(input.rsMlkem, input.kemSeed)
  const psk = await hkdfSha256(LINK2_SALT, concat(input.pairingPsk, ss), LINK2_INFO_PAIR)
  const pro = await prologueV2(input.rs, input.rsMlkem)
  const payload = concat(Uint8Array.of(LINK2_KIND_PAIR), ct, input.hello)
  return handshakeIKpsk2({ s: input.s, rs: input.rs, prologue: pro, payload, ephemeral: input.ephemeral }, psk)
}
