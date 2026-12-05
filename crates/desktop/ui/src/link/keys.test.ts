import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js'
import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import {
  MLDSA65_PK_LEN,
  MLDSA65_SEED_LEN,
  MLDSA65_SIG_LEN,
  MLDSA65_SK_LEN,
  MLKEM768_PK_LEN,
  MLKEM768_SEED_LEN,
  MLKEM768_SK_LEN,
  generateIdentity,
  generateX25519,
  isValidMldsaPub,
  isValidMlkemPub,
  mldsaKeypairFromSeed,
  mldsaSign,
  mldsaVerify,
  mlkemKeypairFromSeed,
} from './keys'

const store = new Map<string, unknown>()
const idbGetMock = vi.fn(async (_store: string, key: string) => store.get(key))
const idbPutMock = vi.fn(async (_store: string, key: string, value: unknown) => {
  store.set(key, value)
})

vi.mock('./idb', () => ({
  idbGet: (...args: [string, string]) => idbGetMock(...args),
  idbPut: (...args: [string, string, unknown]) => idbPutMock(...args),
}))

async function freshKeys() {
  vi.resetModules()
  return import('./keys')
}

beforeEach(() => {
  store.clear()
  idbGetMock.mockClear()
  idbPutMock.mockClear()
})

afterEach(() => {
  vi.clearAllMocks()
})

test('generateIdentity produces valid X25519 + ML-KEM-768 keypair that encapsulates/decapsulates', async () => {
  const seed = new Uint8Array(MLKEM768_SEED_LEN).fill(0x42)
  const id = await generateIdentity(false, seed)
  expect(id.pub.length).toBe(32)
  expect(id.mlkemSeed).toEqual(seed)
  expect(id.mlkemPub.length).toBe(MLKEM768_PK_LEN)
  expect(id.mlkemSecret.length).toBe(MLKEM768_SK_LEN)
  expect(isValidMlkemPub(id.mlkemPub)).toBe(true)

  const { cipherText, sharedSecret } = ml_kem768.encapsulate(id.mlkemPub)
  const recovered = ml_kem768.decapsulate(cipherText, id.mlkemSecret)
  expect(recovered).toEqual(sharedSecret)
})

test('isValidMlkemPub rejects wrong lengths and out-of-modulus FIPS 203 coefficients', () => {
  const { mlkemPub } = mlkemKeypairFromSeed(new Uint8Array(MLKEM768_SEED_LEN).fill(7))
  expect(isValidMlkemPub(mlkemPub)).toBe(true)
  expect(isValidMlkemPub(new Uint8Array(0))).toBe(false)
  expect(isValidMlkemPub(mlkemPub.subarray(0, MLKEM768_PK_LEN - 1))).toBe(false)
  expect(isValidMlkemPub(new Uint8Array(MLKEM768_PK_LEN + 1))).toBe(false)

  // All 0xff in first 1152 bytes encodes 12-bit coefficients = 4095 >= 3329.
  const badMod = new Uint8Array(mlkemPub)
  badMod[0] = 0xff
  badMod[1] = 0x0f
  expect(isValidMlkemPub(badMod)).toBe(false)
  expect(() => ml_kem768.encapsulate(badMod)).toThrow()

  // Last 32 bytes are seed rho (arbitrary bytes are valid).
  const changedRho = new Uint8Array(mlkemPub)
  changedRho.fill(0xff, 1152)
  expect(isValidMlkemPub(changedRho)).toBe(true)
})

test('getIdentity creates and persists X25519 + ML-KEM-768 seed and reloads identically', async () => {
  const k1 = await freshKeys()
  const id1 = await k1.getIdentity()
  expect(id1.pub.length).toBe(32)
  expect(id1.mlkemSeed.length).toBe(MLKEM768_SEED_LEN)
  expect(id1.mlkemPub.length).toBe(MLKEM768_PK_LEN)
  expect(id1.mlkemSecret.length).toBe(MLKEM768_SK_LEN)

  const persisted = store.get('device') as { pkcs8: ArrayBuffer; pub: Uint8Array; mlkemSeed: Uint8Array; mlkemPub: Uint8Array }
  expect(persisted.pkcs8).toBeInstanceOf(ArrayBuffer)
  expect(persisted.mlkemSeed).toEqual(id1.mlkemSeed)
  expect(persisted.mlkemPub).toEqual(id1.mlkemPub)

  // Reload module to bypass in-memory cache; must restore exact same X25519 & ML-KEM keys without rewriting.
  idbPutMock.mockClear()
  const k2 = await freshKeys()
  const id2 = await k2.getIdentity()
  expect(id2.pub).toEqual(id1.pub)
  expect(id2.mlkemSeed).toEqual(id1.mlkemSeed)
  expect(id2.mlkemPub).toEqual(id1.mlkemPub)
  expect(id2.mlkemSecret).toEqual(id1.mlkemSecret)
  expect(idbPutMock).not.toHaveBeenCalled()
})

test('getIdentity lazily adds ML-KEM seed to existing { pkcs8, pub } row without touching X25519 key', async () => {
  const kp = (await crypto.subtle.generateKey({ name: 'X25519' }, true, ['deriveBits'])) as CryptoKeyPair
  const pkcs8 = await crypto.subtle.exportKey('pkcs8', kp.privateKey)
  const pub = new Uint8Array(await crypto.subtle.exportKey('raw', kp.publicKey))
  const pkcs8Snapshot = new Uint8Array(pkcs8.slice(0))
  store.set('device', { pkcs8, pub })

  const k1 = await freshKeys()
  const id1 = await k1.getIdentity()
  expect(id1.pub).toEqual(pub)
  expect(id1.mlkemPub.length).toBe(MLKEM768_PK_LEN)
  expect(id1.mlkemSeed.length).toBe(MLKEM768_SEED_LEN)
  expect(idbPutMock).toHaveBeenCalledTimes(1)

  const updated = store.get('device') as { pkcs8: ArrayBuffer; pub: Uint8Array; mlkemSeed: Uint8Array; mlkemPub: Uint8Array }
  expect(new Uint8Array(updated.pkcs8)).toEqual(pkcs8Snapshot)
  expect(updated.pub).toEqual(pub)
  expect(updated.mlkemSeed).toEqual(id1.mlkemSeed)
  expect(updated.mlkemPub).toEqual(id1.mlkemPub)

  // Subsequent reload reuses the lazily persisted ML-KEM seed without another write.
  idbPutMock.mockClear()
  const k2 = await freshKeys()
  const id2 = await k2.getIdentity()
  expect(id2.pub).toEqual(pub)
  expect(id2.mlkemPub).toEqual(id1.mlkemPub)
  expect(id2.mlkemSecret).toEqual(id1.mlkemSecret)
  expect(idbPutMock).not.toHaveBeenCalled()
})

test('getIdentity stores sibling mlkem:<key> entry for legacy non-extractable CryptoKey rows', async () => {
  const legacy = await generateX25519(false)
  store.set('device', legacy)
  const legacyMesh = await generateX25519(false)
  store.set('mesh-abc', legacyMesh)

  const k1 = await freshKeys()
  const dev1 = await k1.getIdentity()
  expect(dev1.priv).toBe(legacy.priv)
  expect(dev1.pub).toEqual(legacy.pub)
  expect(dev1.mlkemPub.length).toBe(MLKEM768_PK_LEN)
  // Original legacy CryptoKey row untouched; sibling `mlkem:device` created.
  expect(store.get('device')).toBe(legacy)
  const sibling = store.get('mlkem:device') as { mlkemSeed: Uint8Array; mlkemPub: Uint8Array }
  expect(sibling.mlkemSeed).toEqual(dev1.mlkemSeed)
  expect(sibling.mlkemPub).toEqual(dev1.mlkemPub)

  // Per-mesh legacy row uses `mlkem:mesh-abc`.
  const mesh1 = await k1.getIdentity('mesh-abc')
  expect(mesh1.priv).toBe(legacyMesh.priv)
  expect(mesh1.mlkemPub).not.toEqual(dev1.mlkemPub)
  expect(store.get('mlkem:mesh-abc')).toBeDefined()

  // Reload reuses both legacy CryptoKey and sibling ML-KEM + ML-DSA seeds without rewriting.
  idbPutMock.mockClear()
  const k2 = await freshKeys()
  const dev2 = await k2.getIdentity()
  expect(dev2.priv).toBe(legacy.priv)
  expect(dev2.mlkemPub).toEqual(dev1.mlkemPub)
  expect(dev2.mlkemSecret).toEqual(dev1.mlkemSecret)
  expect(dev2.mldsaPub).toEqual(dev1.mldsaPub)
  expect(dev2.mldsaSecret).toEqual(dev1.mldsaSecret)
  expect(idbPutMock).not.toHaveBeenCalled()
})

// ---- ML-DSA-65 (theuth-link-3, design 241) ----

test('mldsaKeypairFromSeed, mldsaSign (hedged & deterministic), and mldsaVerify', () => {
  const seed = new Uint8Array(MLDSA65_SEED_LEN).fill(0x24)
  const { mldsaSeed, mldsaPub, mldsaSecret } = mldsaKeypairFromSeed(seed)
  expect(mldsaSeed).toEqual(seed)
  expect(mldsaPub.length).toBe(MLDSA65_PK_LEN)
  expect(mldsaSecret.length).toBe(MLDSA65_SK_LEN)
  expect(isValidMldsaPub(mldsaPub)).toBe(true)
  expect(isValidMldsaPub(new Uint8Array(0))).toBe(false)
  expect(isValidMldsaPub(mldsaPub.subarray(0, MLDSA65_PK_LEN - 1))).toBe(false)
  expect(isValidMldsaPub(new Uint8Array(MLDSA65_PK_LEN + 1))).toBe(false)
  expect(() => mldsaKeypairFromSeed(new Uint8Array(31))).toThrow()

  const msg = new TextEncoder().encode('theuth-link-3/device-auth\0' + 'x'.repeat(32))

  // Deterministic test seam matches ml_dsa65.sign(..., { extraEntropy: false }) byte-for-byte.
  const det1 = mldsaSign(msg, mldsaSecret, { deterministic: true })
  const det2 = mldsaSign(msg, mldsaSecret, { deterministic: true })
  const rawDet = ml_dsa65.sign(msg, mldsaSecret, { extraEntropy: false })
  expect(det1.length).toBe(MLDSA65_SIG_LEN)
  expect(det1).toEqual(det2)
  expect(det1).toEqual(new Uint8Array(rawDet))
  expect(mldsaVerify(det1, msg, mldsaPub)).toBe(true)

  // Production default is hedged (randomized) and still verifies cleanly.
  const hedged1 = mldsaSign(msg, mldsaSecret)
  const hedged2 = mldsaSign(msg, mldsaSecret)
  expect(hedged1.length).toBe(MLDSA65_SIG_LEN)
  expect(mldsaVerify(hedged1, msg, mldsaPub)).toBe(true)
  expect(mldsaVerify(hedged2, msg, mldsaPub)).toBe(true)
  expect(hedged1).not.toEqual(hedged2)

  // Wrong message, 1-bit flip in sig, wrong pk/sig lengths never throw and return false.
  const flipped = new Uint8Array(det1)
  flipped[100]! ^= 0x01
  expect(mldsaVerify(flipped, msg, mldsaPub)).toBe(false)
  expect(mldsaVerify(det1, new Uint8Array([1, 2, 3]), mldsaPub)).toBe(false)
  expect(mldsaVerify(det1.subarray(0, MLDSA65_SIG_LEN - 1), msg, mldsaPub)).toBe(false)
  expect(mldsaVerify(det1, msg, mldsaPub.subarray(0, MLDSA65_PK_LEN - 1))).toBe(false)
  expect(mldsaVerify(det1, msg, new Uint8Array(MLDSA65_PK_LEN + 1))).toBe(false)
  expect(mldsaVerify(new Uint8Array(MLDSA65_SIG_LEN), msg, mldsaPub)).toBe(false)
})

test('getIdentity lazily adds mldsaSeed to existing link-2 row without touching X25519 or ML-KEM keys', async () => {
  const kp = (await crypto.subtle.generateKey({ name: 'X25519' }, true, ['deriveBits'])) as CryptoKeyPair
  const pkcs8 = await crypto.subtle.exportKey('pkcs8', kp.privateKey)
  const pub = new Uint8Array(await crypto.subtle.exportKey('raw', kp.publicKey))
  const pkcs8Snapshot = new Uint8Array(pkcs8.slice(0))
  const kem = mlkemKeypairFromSeed(new Uint8Array(MLKEM768_SEED_LEN).fill(0x55))
  store.set('device', { pkcs8, pub, mlkemSeed: kem.mlkemSeed, mlkemPub: kem.mlkemPub })

  const k1 = await freshKeys()
  const id1 = await k1.getIdentity()
  expect(id1.pub).toEqual(pub)
  expect(id1.mlkemSeed).toEqual(kem.mlkemSeed)
  expect(id1.mlkemPub).toEqual(kem.mlkemPub)
  expect(id1.mlkemSecret).toEqual(kem.mlkemSecret)
  expect(id1.mldsaSeed.length).toBe(MLDSA65_SEED_LEN)
  expect(id1.mldsaPub.length).toBe(MLDSA65_PK_LEN)
  expect(id1.mldsaSecret.length).toBe(MLDSA65_SK_LEN)
  expect(idbPutMock).toHaveBeenCalledTimes(1)

  const updated = store.get('device') as {
    pkcs8: ArrayBuffer
    pub: Uint8Array
    mlkemSeed: Uint8Array
    mlkemPub: Uint8Array
    mldsaSeed: Uint8Array
    mldsaPub: Uint8Array
  }
  expect(new Uint8Array(updated.pkcs8)).toEqual(pkcs8Snapshot)
  expect(updated.pub).toEqual(pub)
  expect(updated.mlkemSeed).toEqual(kem.mlkemSeed)
  expect(updated.mlkemPub).toEqual(kem.mlkemPub)
  expect(updated.mldsaSeed).toEqual(id1.mldsaSeed)
  expect(updated.mldsaPub).toEqual(id1.mldsaPub)

  // Reload restores exact X25519 + ML-KEM + ML-DSA keys with zero writes.
  idbPutMock.mockClear()
  const k2 = await freshKeys()
  const id2 = await k2.getIdentity()
  expect(id2.pub).toEqual(pub)
  expect(id2.mlkemPub).toEqual(kem.mlkemPub)
  expect(id2.mldsaSeed).toEqual(id1.mldsaSeed)
  expect(id2.mldsaPub).toEqual(id1.mldsaPub)
  expect(id2.mldsaSecret).toEqual(id1.mldsaSecret)
  expect(idbPutMock).not.toHaveBeenCalled()
})

test('getIdentity adds sibling mldsa:<key> for legacy CryptoKey rows without touching existing mlkem:<key>', async () => {
  const legacy = await generateX25519(false)
  const kem = mlkemKeypairFromSeed(new Uint8Array(MLKEM768_SEED_LEN).fill(0x33))
  store.set('device', legacy)
  store.set('mlkem:device', { mlkemSeed: kem.mlkemSeed, mlkemPub: kem.mlkemPub })

  const k1 = await freshKeys()
  const dev1 = await k1.getIdentity()
  expect(dev1.priv).toBe(legacy.priv)
  expect(dev1.mlkemSeed).toEqual(kem.mlkemSeed)
  expect(dev1.mlkemPub).toEqual(kem.mlkemPub)
  expect(dev1.mldsaSeed.length).toBe(MLDSA65_SEED_LEN)
  expect(dev1.mldsaPub.length).toBe(MLDSA65_PK_LEN)
  // Legacy CryptoKey row and existing mlkem:device untouched; only mldsa:device written.
  expect(store.get('device')).toBe(legacy)
  expect(idbPutMock).toHaveBeenCalledTimes(1)
  expect(idbPutMock.mock.calls[0]?.[1]).toBe('mldsa:device')
  const dsaSibling = store.get('mldsa:device') as { mldsaSeed: Uint8Array; mldsaPub: Uint8Array }
  expect(dsaSibling.mldsaSeed).toEqual(dev1.mldsaSeed)
  expect(dsaSibling.mldsaPub).toEqual(dev1.mldsaPub)

  // Reload reuses everything with zero writes.
  idbPutMock.mockClear()
  const k2 = await freshKeys()
  const dev2 = await k2.getIdentity()
  expect(dev2.priv).toBe(legacy.priv)
  expect(dev2.mlkemPub).toEqual(kem.mlkemPub)
  expect(dev2.mldsaPub).toEqual(dev1.mldsaPub)
  expect(dev2.mldsaSecret).toEqual(dev1.mldsaSecret)
  expect(idbPutMock).not.toHaveBeenCalled()
})
