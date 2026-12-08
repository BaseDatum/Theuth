import { onlineManager } from '@tanstack/react-query'
import { type StoreApi, createStore } from 'zustand'
import type { Api } from '@/rpc/bindings/client'
import type { ConnState, RpcClient } from '@/rpc/client'
import { disconnected, ready, type Discovery } from '@/rpc/discovery'
import type { Info } from "@/rpc/bindings/method.rpc_2dcompose.output"
import { scoped } from './engine-scope'

type ConnectionStore = {
  state: ConnState
  client: RpcClient | null
  api: Api | null
  discovery: Discovery
  /** `info()` reply; `null` until the first connection. */
  info: Info | null
  /** Last launch or socket failure shown by the startup screen. */
  error?: string
  /** 217 §4: when the client's pending backoff redials; `null` when none is pending. */
  retryAt: number | null
  /** Redials since the last open. */
  attempt: number
  /** Cancel the backoff and dial now. */
  retryNow(): void
  setConnState(state: ConnState): void
  setClient(client: RpcClient | null, api: Api | null): void
  setDiscovery(discovery: Discovery): void
  setInfo(info: Info | null): void
  setError(error?: string): void
}

export type ConnectionApi = StoreApi<ConnectionStore>

/** One engine's connection (31 §7.4); `useConnection` reads the enclosing engine's. */
export const createConnection = (): ConnectionApi =>
  createStore<ConnectionStore>()((set, get) => ({
    state: 'connecting',
    client: null,
    api: null,
    discovery: disconnected(),
    info: null,
    retryAt: null,
    attempt: 0,
    retryNow: () => get().client?.retryNow(),
    // 217 §4: an open socket has no backoff, whatever order the client's two events arrive in.
    setConnState: (state) => set(state === 'open' ? { state, retryAt: null, attempt: 0 } : { state }),
    setClient: (client, api) => set({ client, api }),
    setDiscovery: (discovery) => set({ discovery }),
    setInfo: (info) => set({ info }),
    setError: (error) => set({ error }),
  }))

/** 227: the connection an `Api` aimed at another machine belongs to (Settings' remote scope), so `refreshInfo` updates that machine's `info`, not the connected engine's. */
export const connectionOfApi = new WeakMap<Api, ConnectionApi>()

/**
 * Whether the router (else the startup screen) shows. Once `info` arrived (or, for pop-outs with `allowBeforeInfo`,
 * once discovery is ready and the API handle is wired so `info` can load in parallel) the app has booted, and it stays
 * on the router through any drop, on every engine kind and however long the phone slept or the desktop was away: the
 * last state stays on screen and only the status line and the in-UI indicators show the connection (217). Only
 * `refused` (the engine needs the user: re-pair or forget) and a failed discovery give the screen back.
 */
export const routerMounted = (s: ConnectionStore, refused: boolean, allowBeforeInfo = false): boolean => {
  if (s.discovery.phase === 'failed') return false
  const booted = s.info !== null || (allowBeforeInfo && !s.error && s.api !== null && ready(s.discovery))
  return booted && (s.state === 'open' || !refused)
}

/**
 * The app has been connected before and is not now (a drop, a backoff, a redial): what a write queues behind
 * (`lib/outbox`) and what pauses reads (`useOnlineFollowsConnection`). A cold start (`info` still `null`) and a closed
 * client are not it: those fail as they always did.
 */
export const connectionLost = (s: Pick<ConnectionStore, 'state' | 'info'>): boolean => s.info !== null && s.state !== 'open' && s.state !== 'closed'

/**
 * Reads follow the socket, not the browser's `navigator.onLine`: while `conn` is down its queries pause (the cached data
 * stays: no error, no skeleton) and the stale ones refetch the moment it is open again. Returns the unfollow.
 */
export function followConnection(conn: ConnectionApi): () => void {
  onlineManager.setEventListener(() => () => undefined)
  const follow = () => onlineManager.setOnline(!connectionLost(conn.getState()))
  follow()
  const off = conn.subscribe(follow)
  return () => {
    off()
    onlineManager.setOnline(true)
  }
}

/** One client's drops: an `open` that ends a drop returns the gap in ms (what decides a cheap or a full reload). */
export type Drops = { next(s: ConnState): number | undefined }

export function watchDrops(): Drops {
  let downAt: number | undefined
  return {
    next(s) {
      if (s === 'reconnecting' && downAt === undefined) downAt = Date.now()
      else if (s === 'open' && downAt !== undefined) {
        const gap = Date.now() - downAt
        downAt = undefined
        return gap
      }
      return undefined
    },
  }
}

/**
 * Mirror `client`'s state and backoff into `conn` until `signal` aborts; `onState` sees every state the store takes.
 * 217 §4: a window coming back to the foreground re-reads the client's current state (after the client's own
 * foreground handling, which registered first), so nothing it missed while hidden lingers.
 */
export function mirror(conn: ConnectionApi, client: Pick<RpcClient, 'state' | 'retry' | 'onState' | 'onRetry'>, signal: AbortSignal, onState: (s: ConnState) => void = () => {}): void {
  if (signal.aborted) return
  // Guarded as well as unlistened: an earlier abort listener may close the client before this one runs.
  const apply = (s: ConnState) => {
    if (signal.aborted) return
    conn.getState().setConnState(s)
    onState(s)
  }
  const offState = client.onState(apply)
  const offRetry = client.onRetry((r) => {
    if (!signal.aborted) conn.setState({ retryAt: r.at, attempt: r.attempt })
  })
  const resync = () => {
    if (signal.aborted || document.visibilityState !== 'visible') return
    const s = client.state
    if (conn.getState().state !== s) apply(s)
    const r = client.retry
    conn.setState(s === 'open' ? { retryAt: null, attempt: 0 } : { retryAt: r.at, attempt: r.attempt })
  }
  document.addEventListener('visibilitychange', resync)
  window.addEventListener('pageshow', resync)
  signal.addEventListener('abort', () => {
    offState()
    offRetry()
    document.removeEventListener('visibilitychange', resync)
    window.removeEventListener('pageshow', resync)
  })
}

export const useConnection = scoped((st) => st.connection)
