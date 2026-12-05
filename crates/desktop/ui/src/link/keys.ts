import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { idbGet, idbPut } from './idb'
import { decode, encode } from '@/lib/base64'

/** ML-KEM-768 (FIPS 203) byte lengths (241 §4.1). */
export const MLKEM768_SEED_LEN = 64
export const MLKEM768_PK_LEN = 1184
export const MLKEM768_CT_LEN = 1088
export const MLKEM768_SS_LEN = 32
export const MLKEM768_SK_LEN = 2400

const MLKEM_Q = 3329

/** X25519 keypair: a private `CryptoKey` and its raw 32-byte public key. */
export type X25519Keypair = { priv: CryptoKey; pub: Uint8Array<ArrayBuffer> }

/** The device's static identity: X25519 keypair plus ML-KEM-768 seed/pub/secret (241 §2.2, §3.5). */
export type Identity = X25519Keypair & {
  mlkemSeed: Uint8Array<ArrayBuffer>
  mlkemPub: Uint8Array<ArrayBuffer>
  mlkemSecret: Uint8Array<ArrayBuffer>
}

const subtle = globalThis.crypto.subtle

/** base64url without padding (engine ids, pairing strings). */
export function b64url(bytes: Uint8Array<ArrayBuffer>): string {
  return encode(bytes).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '')
}

/** Inverse of `b64url`; `null` on bad input. */
export function unb64url(s: string): Uint8Array<ArrayBuffer> | null {
  if (!/^[A-Za-z0-9_-]*$/.test(s)) return null
  try {
    return decode(s.replaceAll('-', '+').replaceAll('_', '/'))
  } catch {
    return null
  }
}

/** `Device.id` as the engine shows it: the first 8 chars of the base64url public key. */
export const deviceId = (pub: Uint8Array<ArrayBuffer>): string => b64url(pub).slice(0, 8)

/**
 * Validate a FIPS 203 ML-KEM-768 encapsulation key: exact 1,184-byte length and
 * every 12-bit coefficient in the packed vector `t` (first 1,152 bytes) strictly `< q = 3329`.
 */
export function isValidMlkemPub(bytes: Uint8Array): boolean {
  if (bytes.length !== MLKEM768_PK_LEN) return false
  for (let i = 0; i < 1152; i += 3) {
    const b0 = bytes[i]!
    const b1 = bytes[i + 1]!
    const b2 = bytes[i + 2]!
    const d1 = b0 | ((b1 & 0x0f) << 8)
    const d2 = (b1 >> 4) | (b2 << 4)
    if (d1 >= MLKEM_Q || d2 >= MLKEM_Q) return false
  }
  return true
}

/** Copy any Uint8Array view into a fresh ArrayBuffer-backed Uint8Array. */
function copyBytes(src: Uint8Array): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(src.byteLength)
  out.set(src)
  return out
}

/** Derive an ML-KEM-768 keypair from a 64-byte FIPS 203 seed (`d ‖ z`). */
export function mlkemKeypairFromSeed(seed: Uint8Array): {
  mlkemSeed: Uint8Array<ArrayBuffer>
  mlkemPub: Uint8Array<ArrayBuffer>
  mlkemSecret: Uint8Array<ArrayBuffer>
} {
  if (seed.byteLength !== MLKEM768_SEED_LEN) throw new Error('keys: invalid ML-KEM-768 seed length')
  const mlkemSeed = copyBytes(seed)
  const { publicKey, secretKey } = ml_kem768.keygen(mlkemSeed)
  return {
    mlkemSeed,
    mlkemPub: copyBytes(publicKey),
    mlkemSecret: copyBytes(secretKey),
  }
}

/** A fresh X25519 keypair (used for Noise ephemerals without ML-KEM keygen overhead). */
export async function generateX25519(extractable = false): Promise<X25519Keypair> {
  const kp = (await subtle.generateKey({ name: 'X25519' }, extractable, ['deriveBits'])) as CryptoKeyPair
  return { priv: kp.privateKey, pub: new Uint8Array(await subtle.exportKey('raw', kp.publicKey)) }
}

/** A fresh X25519 + ML-KEM-768 identity; `extractable` applies to the X25519 private key. */
export async function generateIdentity(extractable = false, mlkemSeed?: Uint8Array): Promise<Identity> {
  const x = await generateX25519(extractable)
  const seed = mlkemSeed ? copyBytes(mlkemSeed) : globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN))
  return { ...x, ...mlkemKeypairFromSeed(seed) }
}

/** PKCS#8 header for a raw 32-byte X25519 private key (RFC 8410). */
const PKCS8_X25519 = Uint8Array.from([0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04, 0x20])

/** Import a raw 32-byte X25519 private key (scripts and tests; the app never sees raw private bytes). */
export async function importPrivate(raw: Uint8Array<ArrayBuffer>, extractable = false): Promise<CryptoKey> {
  const der = new Uint8Array(PKCS8_X25519.length + raw.length)
  der.set(PKCS8_X25519)
  der.set(raw, PKCS8_X25519.length)
  return subtle.importKey('pkcs8', der, { name: 'X25519' }, extractable, ['deriveBits'])
}

/** By IndexedDB key: `device` (engines) and one per mesh id (69 decision 9). */
const identities: Record<string, Promise<Identity>> = {}

/** IndexedDB row: PKCS#8 X25519 private key bytes, raw X25519 public key, and ML-KEM-768 seed/pub. Older rows hold an `X25519Keypair` (`CryptoKey`) or omit `mlkemSeed`. */
type StoredIdentity = {
  pkcs8: ArrayBuffer
  pub: Uint8Array<ArrayBuffer>
  mlkemSeed?: Uint8Array<ArrayBuffer>
  mlkemPub?: Uint8Array<ArrayBuffer>
}

/** Sibling IndexedDB row (`mlkem:<key>`) for legacy non-extractable `CryptoKey` identity rows (241 §3.5). */
type StoredMlkem = {
  mlkemSeed: Uint8Array<ArrayBuffer>
  mlkemPub: Uint8Array<ArrayBuffer>
}

const X25519 = { name: 'X25519' }

function validSeed(v: unknown): Uint8Array<ArrayBuffer> | null {
  if (!ArrayBuffer.isView(v) || v.byteLength !== MLKEM768_SEED_LEN) return null
  return copyBytes(new Uint8Array(v.buffer, v.byteOffset, v.byteLength))
}

/** `priv` can still derive: WKWebView wraps a serialized `CryptoKey` with a master key that does not always survive a relaunch on iOS. */
async function usable({ priv, pub }: X25519Keypair): Promise<boolean> {
  try {
    await subtle.deriveBits({ ...X25519, public: await subtle.importKey('raw', pub, X25519, false, []) }, priv, 256)
    return true
  } catch {
    return false
  }
}

/**
 * The device identity from IndexedDB (`identity`/`device`; `identity/<mesh id>`
 * for a mesh row, so this device is a different identity to each mesh), created
 * on first call. At rest the private key is PKCS#8 bytes (a `CryptoKey` row did
 * not survive an iOS relaunch, which looked like a lost pairing); in memory it is
 * a non-extractable `CryptoKey`. A legacy `CryptoKey` row is kept while it works
 * and gets a sibling `mlkem:<key>` entry for its ML-KEM-768 seed.
 */
export function getIdentity(meshId?: string): Promise<Identity> {
  const key = meshId ?? 'device'
  return (identities[key] ??= load(key))
}

async function load(key: string): Promise<Identity> {
  const stored = await idbGet<X25519Keypair | StoredIdentity>('identity', key).catch(() => undefined)
  if (stored && 'pkcs8' in stored) {
    const priv = await subtle.importKey('pkcs8', stored.pkcs8, X25519, false, ['deriveBits'])
    const pub = copyBytes(stored.pub)
    const existingSeed = validSeed(stored.mlkemSeed)
    if (existingSeed) {
      const kem = mlkemKeypairFromSeed(existingSeed)
      return { priv, pub, ...kem }
    }
    const freshSeed = globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN))
    const kem = mlkemKeypairFromSeed(freshSeed)
    const updated: StoredIdentity = {
      pkcs8: stored.pkcs8,
      pub,
      mlkemSeed: kem.mlkemSeed,
      mlkemPub: kem.mlkemPub,
    }
    await idbPut('identity', key, updated)
    return { priv, pub, ...kem }
  }
  if (stored && (await usable(stored))) {
    const pub = copyBytes(stored.pub)
    const siblingKey = `mlkem:${key}`
    const sibling = await idbGet<StoredMlkem>('identity', siblingKey).catch(() => undefined)
    const existingSeed = validSeed(sibling?.mlkemSeed)
    if (existingSeed) {
      const kem = mlkemKeypairFromSeed(existingSeed)
      return { priv: stored.priv, pub, ...kem }
    }
    const freshSeed = globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN))
    const kem = mlkemKeypairFromSeed(freshSeed)
    const row: StoredMlkem = { mlkemSeed: kem.mlkemSeed, mlkemPub: kem.mlkemPub }
    await idbPut('identity', siblingKey, row)
    return { priv: stored.priv, pub, ...kem }
  }
  const kp = (await subtle.generateKey(X25519, true, ['deriveBits'])) as CryptoKeyPair
  const freshSeed = globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN))
  const kem = mlkemKeypairFromSeed(freshSeed)
  const row: StoredIdentity = {
    pkcs8: await subtle.exportKey('pkcs8', kp.privateKey),
    pub: new Uint8Array(await subtle.exportKey('raw', kp.publicKey)),
    mlkemSeed: kem.mlkemSeed,
    mlkemPub: kem.mlkemPub,
  }
  await idbPut('identity', key, row)
  return { priv: await subtle.importKey('pkcs8', row.pkcs8, X25519, false, ['deriveBits']), pub: row.pub, ...kem }
}
