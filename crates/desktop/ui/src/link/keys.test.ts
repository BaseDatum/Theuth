import { ml_kem768 } from '@noble/post-quantum/ml-kem.js'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import {
  MLKEM768_PK_LEN,
  MLKEM768_SEED_LEN,
  MLKEM768_SK_LEN,
  generateIdentity,
  generateX25519,
  isValidMlkemPub,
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

  // Reload reuses both legacy CryptoKey and sibling ML-KEM seed without rewriting.
  idbPutMock.mockClear()
  const k2 = await freshKeys()
  const dev2 = await k2.getIdentity()
  expect(dev2.priv).toBe(legacy.priv)
  expect(dev2.mlkemPub).toEqual(dev1.mlkemPub)
  expect(dev2.mlkemSecret).toEqual(dev1.mlkemSecret)
  expect(idbPutMock).not.toHaveBeenCalled()
})
