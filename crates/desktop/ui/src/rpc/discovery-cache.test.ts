import { IDBFactory } from 'fake-indexeddb'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { type Capabilities, type DiscoveryDocument, validateDocument } from './discovery'
import { DiscoveryCache, discoveryCacheKey } from './discovery-cache'

function makeDoc(opts?: {
  method?: string
  minor?: number
  plugins?: string[]
}): DiscoveryDocument {
  return {
    openrpc: '1.3.2',
    info: { title: 'theuth-test', version: '1.0.0' },
    methods: [
      {
        name: opts?.method ?? 'ping',
        params: [{ name: 'arg', required: false, schema: { type: 'string' } }],
        result: { schema: { type: 'boolean' }, 'x-theuth-receiverSchema': true },
      },
    ],
    components: { schemas: { Ok: { type: 'boolean' } } },
    'x-theuth': {
      protocolVersion: { major: 1, minor: opts?.minor ?? 0 },
      plugins: opts?.plugins ?? [],
      events: [{ topic: 'agent.events', version: 1, schema: true, receiverSchema: true }],
      subscriptions: [],
    },
  }
}

function makeCaps(hashChar: string, opts?: { major?: number; minor?: number; plugins?: string[] }): Capabilities {
  return {
    serverVersion: '1.0.0',
    protocolVersion: { major: opts?.major ?? 1, minor: opts?.minor ?? 0 },
    schemaHash: hashChar.repeat(64),
    plugins: (opts?.plugins ?? []).map((name) => ({ name })),
  }
}

describe('discoveryCacheKey', () => {
  test('incorporates schemaHash, protocolVersion major/minor, and ordered plugins', () => {
    const base = discoveryCacheKey(makeCaps('a', { major: 1, minor: 0, plugins: ['alpha', 'beta'] }))
    expect(base).not.toBe(discoveryCacheKey(makeCaps('b', { major: 1, minor: 0, plugins: ['alpha', 'beta'] })))
    expect(base).not.toBe(discoveryCacheKey(makeCaps('a', { major: 2, minor: 0, plugins: ['alpha', 'beta'] })))
    expect(base).not.toBe(discoveryCacheKey(makeCaps('a', { major: 1, minor: 1, plugins: ['alpha', 'beta'] })))
    expect(base).not.toBe(discoveryCacheKey(makeCaps('a', { major: 1, minor: 0, plugins: ['beta', 'alpha'] })))
    expect(base).not.toBe(discoveryCacheKey(makeCaps('a', { major: 1, minor: 0, plugins: ['alpha'] })))
    expect(base).toBe(discoveryCacheKey(makeCaps('a', { major: 1, minor: 0, plugins: ['alpha', 'beta'] })))
  })
})

describe('DiscoveryCache with IndexedDB', () => {
  beforeEach(() => {
    vi.stubGlobal('indexedDB', new IDBFactory())
  })
  afterEach(() => {
    vi.unstubAllGlobals()
  })

  test('misses when empty, hits synchronously in memory, and hits IndexedDB after simulating a new window', async () => {
    const cache = new DiscoveryCache({ dbName: 'test-disc-hit-miss', maxEntries: 3 })
    const key = discoveryCacheKey(makeCaps('a'))
    const doc = makeDoc({ method: 'session_list' })
    const raw = JSON.stringify(doc)

    expect(cache.getSync(key)).toBeUndefined()
    expect(await cache.get(key)).toBeUndefined()

    await cache.set(key, doc, raw)
    // Same-window memory hit is synchronous and returns the exact parsed object.
    expect(cache.getSync(key)).toBe(doc)

    // Simulate a brand-new pop-out window (empty JS heap, same origin IndexedDB).
    const popout = new DiscoveryCache({ dbName: 'test-disc-hit-miss', maxEntries: 3 })
    expect(popout.getSync(key)).toBeUndefined()
    const persisted = await popout.getPersisted(key)
    expect(persisted).toEqual(doc)
    // Hit promotes into the pop-out window's synchronous memory layer.
    expect(popout.getSync(key)).toBe(persisted)

    await popout.flush()
    cache.reset()
    popout.reset()
  })

  test('bounds memory and IndexedDB to the 3 most recently used entries', async () => {
    const dbName = 'test-disc-lru'
    const cache = new DiscoveryCache({ dbName, maxEntries: 3 })
    const k1 = discoveryCacheKey(makeCaps('1'))
    const k2 = discoveryCacheKey(makeCaps('2'))
    const k3 = discoveryCacheKey(makeCaps('3'))
    const k4 = discoveryCacheKey(makeCaps('4'))

    await cache.set(k1, makeDoc({ method: 'm1' }))
    await cache.set(k2, makeDoc({ method: 'm2' }))
    await cache.set(k3, makeDoc({ method: 'm3' }))

    // Touch k1 via a fresh pop-out read so k2 becomes the least recently used entry.
    cache.clearMemory()
    expect((await cache.getPersisted(k1))?.methods[0]?.name).toBe('m1')

    // Writing k4 should evict k2 (not k1) from IndexedDB.
    await cache.set(k4, makeDoc({ method: 'm4' }))
    await cache.flush()

    const verifier = new DiscoveryCache({ dbName, maxEntries: 3 })
    expect((await verifier.getPersisted(k1))?.methods[0]?.name).toBe('m1')
    expect(await verifier.getPersisted(k2)).toBeUndefined()
    expect((await verifier.getPersisted(k3))?.methods[0]?.name).toBe('m3')
    expect((await verifier.getPersisted(k4))?.methods[0]?.name).toBe('m4')

    cache.reset()
    verifier.reset()
  })

  test('corrupt or unverified IndexedDB entries fail open as cache misses and are removed', async () => {
    const dbName = 'test-disc-corrupt'
    const cache = new DiscoveryCache({ dbName, maxEntries: 3 })
    const goodKey = discoveryCacheKey(makeCaps('a'))
    const badJsonKey = discoveryCacheKey(makeCaps('b'))
    const unverifiedKey = discoveryCacheKey(makeCaps('c'))
    const wrongShapeKey = discoveryCacheKey(makeCaps('d'))

    // Bootstrap the DB stores first.
    await cache.set(goodKey, makeDoc({ method: 'good' }))
    cache.reset()

    // Inject corrupt records directly into the `docs` store.
    await new Promise<void>((resolve, reject) => {
      const openReq = indexedDB.open(dbName, 1)
      openReq.onsuccess = () => {
        const db = openReq.result
        const tx = db.transaction('docs', 'readwrite')
        const store = tx.objectStore('docs')
        store.put({ v: 1, verified: true, raw: '{not valid json' }, badJsonKey)
        store.put({ v: 1, verified: false, raw: JSON.stringify(makeDoc()) }, unverifiedKey)
        store.put({ v: 1, verified: true, raw: JSON.stringify({ openrpc: '0.0.1' }) }, wrongShapeKey)
        tx.oncomplete = () => { db.close(); resolve() }
        tx.onerror = () => reject(tx.error)
      }
      openReq.onerror = () => reject(openReq.error)
    })

    const reader = new DiscoveryCache({ dbName, maxEntries: 3 })
    expect(await reader.getPersisted(badJsonKey)).toBeUndefined()
    expect(await reader.getPersisted(unverifiedKey)).toBeUndefined()
    expect(await reader.getPersisted(wrongShapeKey)).toBeUndefined()
    expect((await reader.getPersisted(goodKey))?.methods[0]?.name).toBe('good')
    await reader.flush()
    reader.reset()
  })
})

describe('DiscoveryCache fail-open fallbacks', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
  })

  test('falls back silently to memory-only when indexedDB is undefined', async () => {
    vi.stubGlobal('indexedDB', undefined)
    const cache = new DiscoveryCache({ dbName: 'test-disc-no-idb', maxEntries: 2 })
    const key = discoveryCacheKey(makeCaps('a'))
    const doc = makeDoc({ method: 'only_mem' })

    expect(await cache.getPersisted(key)).toBeUndefined()
    await expect(cache.set(key, doc)).resolves.toBeUndefined()
    expect(cache.getSync(key)).toBe(doc)
    cache.clearMemory()
    expect(await cache.get(key)).toBeUndefined()
  })

  test('falls back silently when indexedDB.open throws synchronously (e.g. private browsing)', async () => {
    vi.stubGlobal('indexedDB', {
      open: () => { throw new Error('SecurityError: storage disabled') },
    })
    const cache = new DiscoveryCache({ dbName: 'test-disc-throw-idb' })
    const key = discoveryCacheKey(makeCaps('a'))
    const doc = makeDoc()

    expect(await cache.getPersisted(key)).toBeUndefined()
    await expect(cache.set(key, doc)).resolves.toBeUndefined()
    expect(cache.getSync(key)).toBe(doc)
  })

  test('falls back silently when indexedDB.open fires onerror', async () => {
    vi.stubGlobal('indexedDB', {
      open: () => {
        const req = {} as IDBOpenDBRequest
        queueMicrotask(() => req.onerror?.call(req, new Event('error')))
        return req
      },
    })
    const cache = new DiscoveryCache({ dbName: 'test-disc-err-idb' })
    const key = discoveryCacheKey(makeCaps('a'))
    const doc = makeDoc()

    expect(await cache.getPersisted(key)).toBeUndefined()
    await expect(cache.set(key, doc)).resolves.toBeUndefined()
    expect(cache.getSync(key)).toBe(doc)
  })
})

describe('validateDocument structural guarantees', () => {
  test('accepts valid documents and rejects malformed shapes, duplicates, and dangling $refs', () => {
    const valid = makeDoc()
    expect(validateDocument(valid)).toBe(valid)

    // Bad openrpc version
    expect(() => validateDocument({ ...makeDoc(), openrpc: '1.2.0' })).toThrow()
    // Duplicate method name
    const dupMethod = makeDoc()
    dupMethod.methods.push({ ...dupMethod.methods[0]! })
    expect(() => validateDocument(dupMethod)).toThrow('Duplicate discovery identity')
    // Duplicate param name
    const dupParam = makeDoc()
    dupParam.methods[0]!.params.push({ ...dupParam.methods[0]!.params[0]! })
    expect(() => validateDocument(dupParam)).toThrow('Duplicate discovery identity')
    // Duplicate plugin
    expect(() => validateDocument(makeDoc({ plugins: ['p1', 'p1'] }))).toThrow('Duplicate discovery identity')
    // Duplicate event topic@version
    const dupEvent = makeDoc()
    dupEvent['x-theuth'].events.push({ ...dupEvent['x-theuth'].events[0]! })
    expect(() => validateDocument(dupEvent)).toThrow('Duplicate discovery identity')
    // Dangling $ref
    const badRef = makeDoc()
    badRef.methods[0]!.result.schema = { $ref: '#/components/schemas/DoesNotExist' }
    expect(() => validateDocument(badRef)).toThrow('Invalid discovery reference')
    // Valid $ref
    const goodRef = makeDoc()
    goodRef.methods[0]!.result.schema = { $ref: '#/components/schemas/Ok' }
    expect(validateDocument(goodRef)).toBe(goodRef)
    // Invalid schema value inside components.schemas
    const badSchema = makeDoc() as unknown as { components: { schemas: Record<string, unknown> } }
    badSchema.components.schemas.Broken = 123
    expect(() => validateDocument(badSchema)).toThrow()
  })
})
