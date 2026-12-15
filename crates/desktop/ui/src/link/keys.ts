import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js'
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { idbGet, idbPut } from './idb'
import { decode, encode } from '@/lib/base64'

/** ML-KEM-768 (FIPS 203) byte lengths (241 §4.1). */
export const MLKEM768_SEED_LEN = 64
export const MLKEM768_PK_LEN = 1184
export const MLKEM768_CT_LEN = 1088
export const MLKEM768_SS_LEN = 32
export const MLKEM768_SK_LEN = 2400

/** ML-DSA-65 (FIPS 204) byte lengths (241 §3). */
export const MLDSA65_SEED_LEN = 32
export const MLDSA65_PK_LEN = 1952
export const MLDSA65_SK_LEN = 4032
export const MLDSA65_SIG_LEN = 3309

const MLKEM_Q = 3329

/** X25519 keypair: a private `CryptoKey` and its raw 32-byte public key. */
export type X25519Keypair = { priv: CryptoKey; pub: Uint8Array<ArrayBuffer> }

/** The device's static identity: X25519 keypair plus ML-KEM-768 and ML-DSA-65 seed/pub/secret (241). */
export type Identity = X25519Keypair & {
  mlkemSeed: Uint8Array<ArrayBuffer>
  mlkemPub: Uint8Array<ArrayBuffer>
  mlkemSecret: Uint8Array<ArrayBuffer>
  mldsaSeed: Uint8Array<ArrayBuffer>
  mldsaPub: Uint8Array<ArrayBuffer>
  mldsaSecret: Uint8Array<ArrayBuffer>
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

/**
 * Validate a FIPS 204 ML-DSA-65 verifying (public) key: exact 1,952-byte length
 * (32-byte `rho` plus 1,920-byte packed 10-bit `t1`, where every 10-bit value is valid).
 */
export function isValidMldsaPub(bytes: Uint8Array): boolean {
  return bytes.length === MLDSA65_PK_LEN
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

/** Derive an ML-DSA-65 keypair from a 32-byte FIPS 204 seed (`xi`). */
export function mldsaKeypairFromSeed(seed: Uint8Array): {
  mldsaSeed: Uint8Array<ArrayBuffer>
  mldsaPub: Uint8Array<ArrayBuffer>
  mldsaSecret: Uint8Array<ArrayBuffer>
} {
  if (seed.byteLength !== MLDSA65_SEED_LEN) throw new Error('keys: invalid ML-DSA-65 seed length')
  const mldsaSeed = copyBytes(seed)
  const { publicKey, secretKey } = ml_dsa65.keygen(mldsaSeed)
  return {
    mldsaSeed,
    mldsaPub: copyBytes(publicKey),
    mldsaSecret: copyBytes(secretKey),
  }
}

/**
 * Sign `msg` with ML-DSA-65 (FIPS 204 pure mode, `ctx = b""`).
 * Defaults to hedged signing (FIPS 204 §3.4); pass `{ deterministic: true }`
 * (`{ extraEntropy: false }`) for deterministic interop vector tests (241 §3).
 */
export function mldsaSign(
  msg: Uint8Array,
  secretKey: Uint8Array,
  opts?: { deterministic?: boolean },
): Uint8Array<ArrayBuffer> {
  if (secretKey.byteLength !== MLDSA65_SK_LEN) throw new Error('keys: invalid ML-DSA-65 secret key length')
  const sig = opts?.deterministic
    ? ml_dsa65.sign(msg, secretKey, { extraEntropy: false })
    : ml_dsa65.sign(msg, secretKey)
  return copyBytes(sig)
}

/**
 * Verify an ML-DSA-65 signature over `msg` (FIPS 204 pure mode, `ctx = b""`).
 * Enforces exact `pk` (1,952 B) and `sig` (3,309 B) lengths and catches library
 * exceptions, returning `false` on any malformed input (241 §1.3).
 */
export function mldsaVerify(sig: Uint8Array, msg: Uint8Array, publicKey: Uint8Array): boolean {
  if (publicKey.byteLength !== MLDSA65_PK_LEN || sig.byteLength !== MLDSA65_SIG_LEN) return false
  try {
    return ml_dsa65.verify(sig, msg, publicKey)
  } catch {
    return false
  }
}

/** A fresh X25519 keypair (used for Noise ephemerals without ML-KEM/ML-DSA keygen overhead). */
export async function generateX25519(extractable = false): Promise<X25519Keypair> {
  const kp = (await subtle.generateKey({ name: 'X25519' }, extractable, ['deriveBits'])) as CryptoKeyPair
  return { priv: kp.privateKey, pub: new Uint8Array(await subtle.exportKey('raw', kp.publicKey)) }
}

/** A fresh X25519 + ML-KEM-768 + ML-DSA-65 identity; `extractable` applies to the X25519 private key. */
export async function generateIdentity(
  extractable = false,
  mlkemSeed?: Uint8Array,
  mldsaSeed?: Uint8Array,
): Promise<Identity> {
  const x = await generateX25519(extractable)
  const kemSeed = mlkemSeed ? copyBytes(mlkemSeed) : globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN))
  const dsaSeed = mldsaSeed ? copyBytes(mldsaSeed) : globalThis.crypto.getRandomValues(new Uint8Array(MLDSA65_SEED_LEN))
  return { ...x, ...mlkemKeypairFromSeed(kemSeed), ...mldsaKeypairFromSeed(dsaSeed) }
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

/** IndexedDB row: PKCS#8 X25519 private key bytes, raw X25519 public key, ML-KEM-768 seed/pub, and ML-DSA-65 seed/pub. Older rows hold an `X25519Keypair` (`CryptoKey`) or omit `mlkemSeed`/`mldsaSeed`. */
type StoredIdentity = {
  pkcs8: ArrayBuffer
  pub: Uint8Array<ArrayBuffer>
  mlkemSeed?: Uint8Array<ArrayBuffer>
  mlkemPub?: Uint8Array<ArrayBuffer>
  mldsaSeed?: Uint8Array<ArrayBuffer>
  mldsaPub?: Uint8Array<ArrayBuffer>
}

/** Sibling IndexedDB row (`mlkem:<key>`) for legacy non-extractable `CryptoKey` identity rows (241 §3.5). */
type StoredMlkem = {
  mlkemSeed: Uint8Array<ArrayBuffer>
  mlkemPub: Uint8Array<ArrayBuffer>
}

/** Sibling IndexedDB row (`mldsa:<key>`) for legacy non-extractable `CryptoKey` identity rows (241 §3). */
type StoredMldsa = {
  mldsaSeed: Uint8Array<ArrayBuffer>
  mldsaPub: Uint8Array<ArrayBuffer>
}

const X25519 = { name: 'X25519' }

function validSeed(v: unknown, len: number): Uint8Array<ArrayBuffer> | null {
  if (!ArrayBuffer.isView(v) || v.byteLength !== len) return null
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

/** Raw device secrets exported from IndexedDB for native iOS CallKit Noise handshakes (`ios_call`). */
export type ExportedIdentitySecrets = {
  devicePrivateB64: string
  deviceMlkemSeedB64: string
  deviceMldsaSeedB64: string
}

/**
 * Extract the device's raw X25519 scalar and PQ seeds from IndexedDB so the native iOS
 * CallKit transport (`ios_call.rs`) can own the Noise WebSocket while `WKWebView` is frozen.
 */
export async function exportIdentitySecrets(meshId?: string): Promise<ExportedIdentitySecrets> {
  const key = meshId ?? 'device'
  const id = await getIdentity(meshId)
  const stored = await idbGet<X25519Keypair | StoredIdentity>('identity', key)
  if (!stored || !('pkcs8' in stored)) {
    throw new Error('Device key is not exportable; re-pair this engine to use iOS Talk.')
  }
  const der = new Uint8Array(stored.pkcs8)
  if (der.byteLength < 34 || der[der.byteLength - 34] !== 0x04 || der[der.byteLength - 33] !== 0x20) {
    throw new Error('Unexpected X25519 PKCS#8 key encoding.')
  }
  const rawPriv = copyBytes(der.subarray(der.byteLength - 32))
  return {
    devicePrivateB64: b64url(rawPriv),
    deviceMlkemSeedB64: b64url(id.mlkemSeed),
    deviceMldsaSeedB64: b64url(id.mldsaSeed),
  }
}

/**
 * The device identity from IndexedDB (`identity`/`device`; `identity/<mesh id>`
 * for a mesh row, so this device is a different identity to each mesh), created
 * on first call. At rest the private key is PKCS#8 bytes (a `CryptoKey` row did
 * not survive an iOS relaunch, which looked like a lost pairing); in memory it is
 * a non-extractable `CryptoKey`. A legacy `CryptoKey` row is kept while it works
 * and gets sibling `mlkem:<key>` and `mldsa:<key>` entries for its PQ seeds.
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
    const existingKemSeed = validSeed(stored.mlkemSeed, MLKEM768_SEED_LEN)
    const existingDsaSeed = validSeed(stored.mldsaSeed, MLDSA65_SEED_LEN)
    const kem = mlkemKeypairFromSeed(
      existingKemSeed ?? globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN)),
    )
    const dsa = mldsaKeypairFromSeed(
      existingDsaSeed ?? globalThis.crypto.getRandomValues(new Uint8Array(MLDSA65_SEED_LEN)),
    )
    if (!existingKemSeed || !existingDsaSeed) {
      const updated: StoredIdentity = {
        pkcs8: stored.pkcs8,
        pub,
        mlkemSeed: kem.mlkemSeed,
        mlkemPub: kem.mlkemPub,
        mldsaSeed: dsa.mldsaSeed,
        mldsaPub: dsa.mldsaPub,
      }
      await idbPut('identity', key, updated)
    }
    return { priv, pub, ...kem, ...dsa }
  }
  if (stored && (await usable(stored))) {
    const pub = copyBytes(stored.pub)
    const kemSiblingKey = `mlkem:${key}`
    const kemSibling = await idbGet<StoredMlkem>('identity', kemSiblingKey).catch(() => undefined)
    const existingKemSeed = validSeed(kemSibling?.mlkemSeed, MLKEM768_SEED_LEN)
    const kem = mlkemKeypairFromSeed(
      existingKemSeed ?? globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN)),
    )
    if (!existingKemSeed) {
      const row: StoredMlkem = { mlkemSeed: kem.mlkemSeed, mlkemPub: kem.mlkemPub }
      await idbPut('identity', kemSiblingKey, row)
    }
    const dsaSiblingKey = `mldsa:${key}`
    const dsaSibling = await idbGet<StoredMldsa>('identity', dsaSiblingKey).catch(() => undefined)
    const existingDsaSeed = validSeed(dsaSibling?.mldsaSeed, MLDSA65_SEED_LEN)
    const dsa = mldsaKeypairFromSeed(
      existingDsaSeed ?? globalThis.crypto.getRandomValues(new Uint8Array(MLDSA65_SEED_LEN)),
    )
    if (!existingDsaSeed) {
      const row: StoredMldsa = { mldsaSeed: dsa.mldsaSeed, mldsaPub: dsa.mldsaPub }
      await idbPut('identity', dsaSiblingKey, row)
    }
    return { priv: stored.priv, pub, ...kem, ...dsa }
  }
  const kp = (await subtle.generateKey(X25519, true, ['deriveBits'])) as CryptoKeyPair
  const kem = mlkemKeypairFromSeed(globalThis.crypto.getRandomValues(new Uint8Array(MLKEM768_SEED_LEN)))
  const dsa = mldsaKeypairFromSeed(globalThis.crypto.getRandomValues(new Uint8Array(MLDSA65_SEED_LEN)))
  const row: StoredIdentity = {
    pkcs8: await subtle.exportKey('pkcs8', kp.privateKey),
    pub: new Uint8Array(await subtle.exportKey('raw', kp.publicKey)),
    mlkemSeed: kem.mlkemSeed,
    mlkemPub: kem.mlkemPub,
    mldsaSeed: dsa.mldsaSeed,
    mldsaPub: dsa.mldsaPub,
  }
  await idbPut('identity', key, row)
  return {
    priv: await subtle.importKey('pkcs8', row.pkcs8, X25519, false, ['deriveBits']),
    pub: row.pub,
    ...kem,
    ...dsa,
  }
}
