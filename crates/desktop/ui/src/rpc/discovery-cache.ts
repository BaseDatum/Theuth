import type { Capabilities, DiscoveryDocument } from '@/rpc/discovery'

const DB_NAME = 'theuth-discovery-cache'
const DB_VERSION = 1
const DOCS_STORE = 'docs'
const META_STORE = 'meta'
const ENTRY_VERSION = 1
const DEFAULT_MAX_ENTRIES = 3

type PersistedDoc = {
  v: number
  verified: true
  raw: string
}

type PersistedMeta = {
  accessedAt: number
}

function isObject(v: unknown): v is Record<string, unknown> {
  return v !== null && typeof v === 'object' && !Array.isArray(v)
}

/** O(1) top-level sanity check so a corrupted IDB record falls back to a miss cleanly. */
function isPlausibleDocument(v: unknown): v is DiscoveryDocument {
  if (!isObject(v) || v.openrpc !== '1.3.2') return false
  if (!isObject(v.info) || typeof v.info.title !== 'string' || typeof v.info.version !== 'string') return false
  if (!Array.isArray(v.methods)) return false
  if (!isObject(v.components) || !isObject(v.components.schemas)) return false
  const ext = v['x-theuth']
  if (!isObject(ext)) return false
  if (!isObject(ext.protocolVersion)) return false
  if (typeof ext.protocolVersion.major !== 'number' || typeof ext.protocolVersion.minor !== 'number') return false
  if (!Array.isArray(ext.plugins) || !Array.isArray(ext.events) || !Array.isArray(ext.subscriptions)) return false
  return true
}

function idbReq<T>(r: IDBRequest<T>): Promise<T> {
  const { promise, resolve, reject } = Promise.withResolvers<T>()
  r.onsuccess = () => resolve(r.result)
  r.onerror = () => reject(r.error ?? new Error('IndexedDB request failed'))
  return promise
}

function idbTxDone(tx: IDBTransaction): Promise<void> {
  const { promise, resolve, reject } = Promise.withResolvers<void>()
  tx.oncomplete = () => resolve()
  tx.onerror = tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction failed'))
  return promise
}

/**
 * Build the cache key from `rpc.capabilities` without any URLs, tokens, or secrets.
 * Includes the SHA-256 `schemaHash`, wire protocol major/minor, and ordered plugin list
 * so an engine switch, upgrade, or plugin change never reuses a stale document.
 */
export function discoveryCacheKey(capabilities: Capabilities): string {
  return JSON.stringify([
    ENTRY_VERSION,
    capabilities.schemaHash,
    capabilities.protocolVersion.major,
    capabilities.protocolVersion.minor,
    capabilities.plugins.map((p) => p.name),
  ])
}

/**
 * Two-tier LRU cache for SHA-256-verified OpenRPC discovery documents:
 * 1. Synchronous in-memory Map (instant on same-window reconnects / multiple clients).
 * 2. Persistent IndexedDB store shared across same-origin windows (Tauri pop-outs).
 *
 * Persists the verified raw JSON string (rather than structured-cloning thousands of
 * nested schema objects) alongside a tiny `meta` store for LRU timestamps so reads and
 * writes avoid main-thread structured-clone stalls and eviction never reads large blobs.
 *
 * Always fails open: missing/errored/blocked IndexedDB silently degrades to memory-only.
 */
export class DiscoveryCache {
  readonly #dbName: string
  readonly #maxEntries: number
  #memory = new Map<string, DiscoveryDocument>()
  #db: Promise<IDBDatabase | null> | undefined
  #openDb: IDBDatabase | null = null
  #clock = 0
  #pendingWrites = new Set<Promise<void>>()

  constructor(opts?: { dbName?: string; maxEntries?: number }) {
    this.#dbName = opts?.dbName ?? DB_NAME
    this.#maxEntries = Math.max(1, opts?.maxEntries ?? DEFAULT_MAX_ENTRIES)
  }

  #nextStamp(): number {
    const now = Date.now()
    this.#clock = now > this.#clock ? now : this.#clock + 1
    return this.#clock
  }

  /** Fast synchronous lookup in the in-memory layer; refreshes LRU recency on hit. */
  getSync(key: string): DiscoveryDocument | undefined {
    const hit = this.#memory.get(key)
    if (!hit) return undefined
    this.#memory.delete(key)
    this.#memory.set(key, hit)
    if (this.#openDb) this.#touchPersisted(this.#openDb, key)
    return hit
  }

  /** Record a verified document in the bounded in-memory LRU layer. */
  setMemory(key: string, doc: DiscoveryDocument): void {
    this.#memory.delete(key)
    this.#memory.set(key, doc)
    while (this.#memory.size > this.#maxEntries) {
      const oldest = this.#memory.keys().next().value
      if (oldest === undefined) break
      this.#memory.delete(oldest)
    }
  }

  /**
   * Look up a previously verified document in IndexedDB and promote it to memory.
   * Returns `undefined` on miss or any IndexedDB failure (fail-open).
   */
  async getPersisted(key: string): Promise<DiscoveryDocument | undefined> {
    const db = await this.#open()
    if (!db) return undefined
    try {
      const tx = db.transaction(DOCS_STORE, 'readonly')
      const entry = await idbReq<unknown>(tx.objectStore(DOCS_STORE).get(key))
      if (!isObject(entry) || entry.v !== ENTRY_VERSION || entry.verified !== true || typeof entry.raw !== 'string') {
        if (entry !== undefined) this.#trackWrite(this.#deleteKey(db, key))
        return undefined
      }
      const parsed: unknown = JSON.parse(entry.raw)
      if (!isPlausibleDocument(parsed)) {
        this.#trackWrite(this.#deleteKey(db, key))
        return undefined
      }
      this.setMemory(key, parsed)
      // Start the tiny metadata touch synchronously before returning so IndexedDB orders it
      // ahead of any subsequent write/eviction transaction without blocking the caller.
      this.#touchPersisted(db, key)
      return parsed
    } catch {
      return undefined
    }
  }

  /** Combined lookup: synchronous memory hit first, then IndexedDB. */
  async get(key: string): Promise<DiscoveryDocument | undefined> {
    const mem = this.getSync(key)
    if (mem) return mem
    return this.getPersisted(key)
  }

  /**
   * Persist a verified document in IndexedDB and bound stored entries to `maxEntries`.
   * Never throws: storage errors degrade silently to the in-memory layer.
   */
  setPersisted(key: string, doc: DiscoveryDocument, raw?: string): Promise<void> {
    const work = this.#writePersisted(key, doc, raw)
    this.#trackWrite(work)
    return work
  }

  /** Store in both memory (synchronously) and IndexedDB (asynchronously). */
  set(key: string, doc: DiscoveryDocument, raw?: string): Promise<void> {
    this.setMemory(key, doc)
    return this.setPersisted(key, doc, raw)
  }

  /** Clear only the in-memory layer (useful for tests simulating a fresh pop-out window). */
  clearMemory(): void {
    this.#memory.clear()
  }

  /** Wait for any in-flight background IndexedDB writes/touches to settle (for deterministic tests). */
  async flush(): Promise<void> {
    while (this.#pendingWrites.size > 0) {
      await Promise.allSettled([...this.#pendingWrites])
    }
  }

  /** Forget cached memory entries and the open IDB handle (useful when tests swap `indexedDB`). */
  reset(): void {
    this.#memory.clear()
    this.#clock = 0
    this.#openDb = null
    const prev = this.#db
    this.#db = undefined
    if (prev) {
      void prev.then((d) => { try { d?.close() } catch { /* ignore */ } }).catch(() => undefined)
    }
  }

  #trackWrite(p: Promise<void>): void {
    const tracked = p.catch(() => undefined).finally(() => {
      this.#pendingWrites.delete(tracked)
    })
    this.#pendingWrites.add(tracked)
  }

  #touchPersisted(db: IDBDatabase, key: string): void {
    try {
      const tx = db.transaction(META_STORE, 'readwrite')
      const stamp: PersistedMeta = { accessedAt: this.#nextStamp() }
      tx.objectStore(META_STORE).put(stamp, key)
      this.#trackWrite(idbTxDone(tx))
    } catch {
      // Fail open: ignore touch failures.
    }
  }

  async #deleteKey(db: IDBDatabase, key: string): Promise<void> {
    try {
      const tx = db.transaction([DOCS_STORE, META_STORE], 'readwrite')
      tx.objectStore(DOCS_STORE).delete(key)
      tx.objectStore(META_STORE).delete(key)
      await idbTxDone(tx)
    } catch {
      // Fail open.
    }
  }

  async #writePersisted(key: string, doc: DiscoveryDocument, raw?: string): Promise<void> {
    const db = await this.#open()
    if (!db) return
    try {
      const payload = raw ?? JSON.stringify(doc)
      const entry: PersistedDoc = { v: ENTRY_VERSION, verified: true, raw: payload }
      const meta: PersistedMeta = { accessedAt: this.#nextStamp() }
      const tx = db.transaction([DOCS_STORE, META_STORE], 'readwrite')
      const docsStore = tx.objectStore(DOCS_STORE)
      const metaStore = tx.objectStore(META_STORE)
      docsStore.put(entry, key)
      metaStore.put(meta, key)

      // Prune oldest entries synchronously inside the IDB request callback (keeping the
      // transaction active across Safari/WKWebView) using only the lightweight `meta` store.
      const keysReq = metaStore.getAllKeys()
      const metasReq = metaStore.getAll()
      metasReq.onsuccess = () => {
        const keys = keysReq.result
        const metas = metasReq.result as PersistedMeta[]
        if (keys.length <= this.#maxEntries) return
        const ranked: { key: IDBValidKey; accessedAt: number }[] = []
        for (let i = 0; i < keys.length; i++) {
          const k = keys[i]!
          if (k === key) continue
          const m = metas[i]
          ranked.push({ key: k, accessedAt: isObject(m) && typeof m.accessedAt === 'number' ? m.accessedAt : 0 })
        }
        ranked.sort((a, b) => a.accessedAt - b.accessedAt)
        const excess = keys.length - this.#maxEntries
        for (let i = 0; i < excess && i < ranked.length; i++) {
          const victim = ranked[i]!.key
          docsStore.delete(victim)
          metaStore.delete(victim)
        }
      }
      await idbTxDone(tx)
    } catch {
      // Fail open: quota/private-mode/closed-db errors never break discovery.
    }
  }

  #open(): Promise<IDBDatabase | null> {
    if (this.#db) return this.#db
    if (typeof indexedDB === 'undefined') return Promise.resolve(null)
    const { promise, resolve } = Promise.withResolvers<IDBDatabase | null>()
    const p = promise
    this.#db = p
    try {
      const openReq = indexedDB.open(this.#dbName, DB_VERSION)
      openReq.onupgradeneeded = () => {
        const d = openReq.result
        if (!d.objectStoreNames.contains(DOCS_STORE)) d.createObjectStore(DOCS_STORE)
        if (!d.objectStoreNames.contains(META_STORE)) d.createObjectStore(META_STORE)
      }
      openReq.onsuccess = () => {
        const d = openReq.result
        if (this.#db !== p) {
          try { d.close() } catch { /* ignore */ }
          resolve(null)
          return
        }
        this.#openDb = d
        d.onversionchange = () => {
          try { d.close() } catch { /* ignore */ }
          if (this.#openDb === d) this.#openDb = null
          if (this.#db === p) this.#db = undefined
        }
        d.onclose = () => {
          if (this.#openDb === d) this.#openDb = null
          if (this.#db === p) this.#db = undefined
        }
        resolve(d)
      }
      openReq.onerror = () => {
        if (this.#db === p) this.#db = undefined
        resolve(null)
      }
      openReq.onblocked = () => {
        if (this.#db === p) this.#db = undefined
        resolve(null)
      }
    } catch {
      if (this.#db === p) this.#db = undefined
      resolve(null)
    }
    return p
  }
}

/** Shared cross-window discovery cache used by `RpcClient`. */
export const sharedDiscoveryCache = new DiscoveryCache()
