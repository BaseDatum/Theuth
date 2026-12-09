import { readFileSync } from 'node:fs'
import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js'
import { afterEach, describe, expect, test, vi } from 'vitest'

const idbStore = new Map<string, unknown>()
const idbGetMock = vi.fn(async (_store: string, key: string) => idbStore.get(key))
const idbPutMock = vi.fn(async (_store: string, key: string, value: unknown) => {
  idbStore.set(key, value)
})

vi.mock('./idb', () => ({
  idbGet: (...args: [string, string]) => idbGetMock(...args),
  idbPut: (...args: [string, string, unknown]) => idbPutMock(...args),
}))
import {
  type Identity,
  MLDSA65_PK_LEN,
  MLDSA65_SEED_LEN,
  MLDSA65_SIG_LEN,
  b64url,
  generateIdentity,
  mldsaKeypairFromSeed,
  unb64url,
} from './keys'
import {
  type NodeStage,
  StageReadNetworkError,
  type StageRec,
  readNodeStage,
  stageIdForPub,
} from './stage-read'

const FIXTURE_URL = new URL('../../../../relay/tests/fixtures/stage_read_vector.json', import.meta.url)

const DEVICE_SEED = new Uint8Array(MLDSA65_SEED_LEN).fill(0x22)
const ENGINE_SEED = new Uint8Array(MLDSA65_SEED_LEN).fill(0x11)
const FIXED_AT = 1_700_000_000

const utf8 = new TextEncoder()
const toHex = (b: Uint8Array): string => Buffer.from(b).toString('hex')

type StageReadVector = {
  device_seed_hex: string
  engine_seed_hex: string
  engine_pub_b64url: string
  stage_id: string
  at: number
  body: {
    device_pubkey: string
    at: number
    sig: string
  }
}

async function makeDeviceIdentity(seed: Uint8Array = DEVICE_SEED): Promise<Identity> {
  return generateIdentity(false, undefined, seed)
}

function makeEngine(mldsaPub: string | undefined, overrides: Partial<{ id: string; relayHost: string; secure: boolean }> = {}) {
  return {
    id: overrides.id ?? 'engine-x25519-id',
    relayHost: overrides.relayHost ?? 'relay.example:8787',
    secure: overrides.secure ?? true,
    mldsaPub,
  }
}

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

describe('stageIdForPub', () => {
  test('hashes raw bytes and base64url identically to 43-char unpadded base64url', async () => {
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const fromBytes = await stageIdForPub(eng.mldsaPub)
    const fromB64 = await stageIdForPub(b64url(eng.mldsaPub))
    expect(fromBytes).toBe(fromB64)
    expect(fromBytes).toMatch(/^[A-Za-z0-9_-]{43}$/)
  })

  test('rejects invalid ML-DSA-65 public keys', async () => {
    await expect(stageIdForPub(new Uint8Array(32))).rejects.toThrow(/invalid ML-DSA-65/)
    await expect(stageIdForPub('not!valid!b64')).rejects.toThrow(/invalid ML-DSA-65/)
  })
})

describe('readNodeStage', () => {
  test('maps 200 known response and signs request verifiable with ml_dsa65', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const enginePubB64 = b64url(eng.mldsaPub)
    const expectedStageId = await stageIdForPub(eng.mldsaPub)
    const nowMs = 1_700_000_042_987
    const expectedAt = Math.floor(nowMs / 1000)

    const lastRec: StageRec = {
      stage: 'restarting',
      version: '2.44.0',
      target_version: '2.44.1',
      error: null,
      at_ms: 1_700_000_040_000,
    }
    const prevRec: StageRec = {
      stage: 'installing',
      version: '2.44.0',
      target_version: '2.44.1',
      error: null,
      at_ms: 1_700_000_030_000,
    }

    let capturedUrl = ''
    let capturedInit: RequestInit | undefined
    const fakeFetch: typeof fetch = async (input, init) => {
      capturedUrl = String(input)
      capturedInit = init
      return new Response(
        JSON.stringify({
          stage_id: expectedStageId,
          last: lastRec,
          history: [lastRec, prevRec],
          updated_ms: 1_700_000_040_123,
        }),
        { status: 200, headers: { 'content-type': 'application/json' } },
      )
    }

    const res: NodeStage = await readNodeStage(makeEngine(enginePubB64), {
      fetch: fakeFetch,
      now: () => nowMs,
      identity: async () => device,
    })

    expect(res).toEqual({
      state: 'known',
      stage_id: expectedStageId,
      last: lastRec,
      history: [lastRec, prevRec],
      updated_ms: 1_700_000_040_123,
    })

    expect(capturedUrl).toBe(`https://relay.example:8787/stage/v1/${expectedStageId}/read`)
    expect(capturedInit?.method).toBe('POST')
    expect((capturedInit?.headers as Record<string, string>)['content-type']).toBe('application/json')

    const sent = JSON.parse(String(capturedInit?.body)) as { device_pubkey: string; at: number; sig: string }
    expect(sent.device_pubkey).toBe(b64url(device.mldsaPub))
    expect(sent.at).toBe(expectedAt)
    expect(Math.abs(sent.at - Math.floor(nowMs / 1000))).toBeLessThanOrEqual(120)

    const sigBytes = unb64url(sent.sig)
    const pkBytes = unb64url(sent.device_pubkey)
    expect(sigBytes?.byteLength).toBe(MLDSA65_SIG_LEN)
    expect(pkBytes?.byteLength).toBe(MLDSA65_PK_LEN)

    const expectedMsg = utf8.encode(`theuth/stage-read/v1\n${expectedStageId}\n${sent.at}`)
    expect(ml_dsa65.verify(sigBytes!, expectedMsg, pkBytes!)).toBe(true)
  })

  test('uses http scheme when secure is false', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const expectedStageId = await stageIdForPub(eng.mldsaPub)
    let capturedUrl = ''
    const fakeFetch: typeof fetch = async (input) => {
      capturedUrl = String(input)
      return new Response('', { status: 404 })
    }

    const res = await readNodeStage(makeEngine(b64url(eng.mldsaPub), { secure: false, relayHost: '127.0.0.1:8787' }), {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
      identity: async () => device,
    })

    expect(res).toEqual({ state: 'unknown' })
    expect(capturedUrl).toBe(`http://127.0.0.1:8787/stage/v1/${expectedStageId}/read`)
  })

  test('404 returns unknown', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const fakeFetch: typeof fetch = async () => new Response('', { status: 404 })
    const res = await readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
      identity: async () => device,
    })
    expect(res).toEqual({ state: 'unknown' })
  })

  test('403 returns unknown', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const fakeFetch: typeof fetch = async () => new Response('', { status: 403 })
    const res = await readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
      identity: async () => device,
    })
    expect(res).toEqual({ state: 'unknown' })
  })

  test('missing or invalid mldsaPub returns unknown without calling fetch', async () => {
    const device = await makeDeviceIdentity()
    const fetchSpy = vi.fn<typeof fetch>()

    expect(
      await readNodeStage(makeEngine(undefined), { fetch: fetchSpy, identity: async () => device }),
    ).toEqual({ state: 'unknown' })
    expect(
      await readNodeStage(makeEngine(''), { fetch: fetchSpy, identity: async () => device }),
    ).toEqual({ state: 'unknown' })
    expect(
      await readNodeStage(makeEngine('not-a-valid-key'), { fetch: fetchSpy, identity: async () => device }),
    ).toEqual({ state: 'unknown' })
    expect(fetchSpy).not.toHaveBeenCalled()
  })

  test('missing relayHost returns unknown without calling fetch', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const fetchSpy = vi.fn<typeof fetch>()

    expect(
      await readNodeStage(makeEngine(b64url(eng.mldsaPub), { relayHost: '' }), {
        fetch: fetchSpy,
        identity: async () => device,
      }),
    ).toEqual({ state: 'unknown' })
    expect(fetchSpy).not.toHaveBeenCalled()
  })

  test('missing identity returns unknown without calling fetch', async () => {
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const fetchSpy = vi.fn<typeof fetch>()

    const res = await readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
      fetch: fetchSpy,
      identity: async () => null,
    })
    expect(res).toEqual({ state: 'unknown' })
    expect(fetchSpy).not.toHaveBeenCalled()
  })

  test('fetch rejection throws retryable StageReadNetworkError', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const fakeFetch: typeof fetch = async () => {
      throw new TypeError('Failed to fetch')
    }

    const err = await readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
      identity: async () => device,
    }).catch((e: unknown) => e)

    expect(err).toBeInstanceOf(StageReadNetworkError)
    expect((err as StageReadNetworkError).retryable).toBe(true)
  })

  test('429 and 5xx throw retryable StageReadNetworkError', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    for (const status of [429, 500, 502, 503]) {
      const fakeFetch: typeof fetch = async () => new Response('err', { status })
      const err = await readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
        fetch: fakeFetch,
        now: () => FIXED_AT * 1000,
        identity: async () => device,
      }).catch((e: unknown) => e)

      expect(err).toBeInstanceOf(StageReadNetworkError)
      expect((err as StageReadNetworkError).retryable).toBe(true)
    }
  })

  test('5 s timeout aborts request and throws retryable StageReadNetworkError', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    vi.useFakeTimers()

    let fetchEntered!: () => void
    const entered = new Promise<void>((resolve) => {
      fetchEntered = resolve
    })

    const fakeFetch: typeof fetch = (_input, init) => {
      fetchEntered()
      return new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => {
          reject(new DOMException('The operation was aborted.', 'AbortError'))
        })
      })
    }

    const promise = readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
      identity: async () => device,
    })

    const caught = promise.catch((e: unknown) => e)
    await entered
    await vi.advanceTimersByTimeAsync(5_000)
    const err = await caught

    expect(err).toBeInstanceOf(StageReadNetworkError)
    expect((err as StageReadNetworkError).retryable).toBe(true)
  })

  test('200 with malformed body returns unknown', async () => {
    const device = await makeDeviceIdentity()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const badBodies = [
      'not json',
      JSON.stringify({}),
      JSON.stringify({ stage_id: 'abc', last: { stage: 'bogus', version: '1.0', target_version: null, error: null, at_ms: 1 }, history: [], updated_ms: 1 }),
      JSON.stringify({ stage_id: 'abc', last: { stage: 'ready', version: '1.0', target_version: null, error: null, at_ms: 1 }, history: 'nope', updated_ms: 1 }),
    ]

    for (const body of badBodies) {
      const fakeFetch: typeof fetch = async () => new Response(body, { status: 200 })
      const res = await readNodeStage(makeEngine(b64url(eng.mldsaPub)), {
        fetch: fakeFetch,
        now: () => FIXED_AT * 1000,
        identity: async () => device,
      })
      expect(res).toEqual({ state: 'unknown' })
    }
  })

  test('cross-implementation deterministic vector matches committed fixture', async () => {
    const device = await makeDeviceIdentity(DEVICE_SEED)
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const enginePubB64 = b64url(eng.mldsaPub)
    const stageId = await stageIdForPub(eng.mldsaPub)

    let capturedBody = ''
    const fakeFetch: typeof fetch = async (_input, init) => {
      capturedBody = String(init?.body ?? '')
      return new Response('', { status: 404 })
    }

    await readNodeStage(makeEngine(enginePubB64), {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
      identity: async () => device,
      deterministic: true,
    })

    const produced: StageReadVector = {
      device_seed_hex: toHex(DEVICE_SEED),
      engine_seed_hex: toHex(ENGINE_SEED),
      engine_pub_b64url: enginePubB64,
      stage_id: stageId,
      at: FIXED_AT,
      body: JSON.parse(capturedBody) as StageReadVector['body'],
    }

    const committed = JSON.parse(readFileSync(FIXTURE_URL, 'utf8')) as StageReadVector
    expect(produced).toEqual(committed)
  })

  test('default identity uses getIdentity(undefined) for engine and getIdentity(id) for mesh', async () => {
    idbStore.clear()
    idbGetMock.mockClear()
    const eng = mldsaKeypairFromSeed(ENGINE_SEED)
    const enginePubB64 = b64url(eng.mldsaPub)
    const seenPubs: string[] = []
    const fakeFetch: typeof fetch = async (_input, init) => {
      const parsed = JSON.parse(String(init?.body ?? '{}')) as { device_pubkey: string }
      seenPubs.push(parsed.device_pubkey)
      return new Response('', { status: 404 })
    }

    await readNodeStage(makeEngine(enginePubB64), { fetch: fakeFetch, now: () => FIXED_AT * 1000 })
    expect(idbGetMock).toHaveBeenCalledWith('identity', 'device')

    await readNodeStage({ ...makeEngine(enginePubB64, { id: 'mesh-row-id' }), kind: 'mesh' }, {
      fetch: fakeFetch,
      now: () => FIXED_AT * 1000,
    })
    expect(idbGetMock).toHaveBeenCalledWith('identity', 'mesh-row-id')
    expect(seenPubs).toHaveLength(2)
    expect(seenPubs[0]).not.toBe(seenPubs[1])
  })
})
