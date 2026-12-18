import { onlineManager } from '@tanstack/react-query'
import { type StoreApi, createStore } from 'zustand'
import { type Engine, LOCAL } from '@/link/engines'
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
 * Whether `engine` already has a paired/prior-session relationship so its UI should mount immediately on cold launch
 * while connecting instead of blocking behind `StartupScreen`:
 * - Any paired remote or mesh engine (`pairedAt > 0`): always renders immediately (StartupScreen only if refused or discovery fails).
 * - Local engine on iOS: renders immediately once previously booted (persisted last route) or paired; first-ever launch still gets StartupScreen.
 * - Desktop local daemon: 254 P3 — renders immediately when the shell kept a boot snapshot of the last session
 *   (`desktopSnapshot`), marked stale until live; else keeps `LocalStartup` (migrations/launch log) until first `info()`.
 *   Either way it stays mounted through any drop.
 */
export function canMountBeforeInfo(
  engine: string,
  engines: readonly Pick<Engine, 'id' | 'pairedAt'>[],
  hasSavedRoute: boolean,
  ios: boolean,
  desktopSnapshot = false,
): boolean {
  if (engine !== LOCAL) return engines.some((h) => h.id === engine && h.pairedAt > 0)
  if (desktopSnapshot) return true
  return ios && (hasSavedRoute || engines.some((h) => h.pairedAt > 0))
}

/**
 * Whether the router (else the startup screen) shows. Once `info` arrived (or `paired` is true for an already-paired
 * engine / previously-used mobile app, or for pop-outs with `allowBeforeInfo` once discovery is ready and the API handle
 * is wired) the app renders its last known UI at once and stays on the router through any drop, on every engine kind and
 * however long the phone slept or the desktop was away: only the status line and in-UI indicators show the connection
 * (217). Only first-ever unpaired launch, `refused` (the engine needs the user: re-pair or forget), and a failed
 * discovery show the startup screen.
 */
export const routerMounted = (
  s: ConnectionStore,
  refused: boolean,
  allowBeforeInfo = false,
  paired = false,
): boolean => {
  if (s.discovery.phase === 'failed') return false
  if (refused && s.state !== 'open') return false
  if (s.info !== null) return true
  if (paired) return true
  return allowBeforeInfo && !s.error && s.api !== null && ready(s.discovery)
}

/**
 * The connection is not open yet (connecting on cold launch, a drop, a backoff, or a redial): what a write queues behind
 * (`lib/outbox`) and what pauses reads (`followConnection`). An open or explicitly closed client is not it.
 */
export const connectionLost = (s: Pick<ConnectionStore, 'state'>): boolean => s.state !== 'open' && s.state !== 'closed'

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
