import { useQuerySupport } from '@/rpc/capabilities'
// 160 §6.1–6.4: the costs data never loads in front of the user. `CostsPrefetch` (mounted once in the shell) paints the
// IndexedDB snapshot, fetches `cost_cube`, follows `CostCubeChanged` with deltas and writes the merged cube back at idle;
// the page reads it synchronously through `useCostIndex`. `?sim=costs` serves the synthetic fixture instead.

import { keepPreviousData, type QueryClient, useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query'
import { useCallback, useEffect, useRef } from 'react'
import { useCostsVisible } from '@/components/costs/ui'
import { costCallsFixture, costsFixture, limitsFixture } from '@/dev/costs-fixture'
import { forEngine } from '@/lib/engine-call'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { CostCallsQuery } from '@/rpc/bindings/method.agent.input'
import type { CostCallsPage } from "@/rpc/bindings/method.agent.output"
import type { CostCube } from "@/rpc/bindings/method.agent.output"
import { useScope } from '@/store/engine-scope'
import { on } from '@/store/sessions'
import { defaultTz, type Index, emptyCube, index, merge } from './cube'
import { loadCube, saveCube } from './persist'

export const CUBE_KEY = ['costs', 'cube'] as const
export const LIMITS_KEY = ['costs', 'limits'] as const
export const CALLS_KEY = ['costs', 'calls'] as const

export type CostsSim = 'costs' | 'costs-file' | null

/**
 * `?sim=costs`: the committed synthetic fixture. `?sim=costs-file` (only when a local build sets `VITE_COSTS_FIXTURE_URL`): a cube JSON at that URL,
 * for local screenshots against a real-shaped cube that is never committed.
 */
export function costsSim(search = typeof location === 'undefined' ? '' : location.search): CostsSim {
  const v = new URLSearchParams(search).get('sim')
  return v === 'costs' ? 'costs' : v === 'costs-file' && import.meta.env.VITE_COSTS_FIXTURE_URL ? 'costs-file' : null
}

/** The held cube; `emptyCube()` until the snapshot or the engine answers (never a loading state). */
export function useCostCube(): CostCube {
  const q = useQuery({ queryKey: CUBE_KEY, queryFn: () => emptyCube(), enabled: false, staleTime: Infinity, gcTime: Infinity, refetchOnWindowFocus: false })
  return q.data ?? emptyHeld()
}
/** The one shared empty cube (stable identity), built on first use: `emptyCube` is an import, not safe to call at module top level. */
let EMPTY: CostCube | undefined
const emptyHeld = (): CostCube => (EMPTY ??= emptyCube())
const CUBE_HASH = JSON.stringify(CUBE_KEY)

const indexes = new WeakMap<CostCube, Map<string, Index>>()

/** The typed index of `cube` for `tz`, built once per cube. */
function indexFor(cube: CostCube, tz: string): Index {
  let byTz = indexes.get(cube)
  if (!byTz) indexes.set(cube, (byTz = new Map()))
  let ix = byTz.get(tz)
  if (!ix) byTz.set(tz, (ix = index(cube, tz)))
  return ix
}

/** The typed index of the held cube for `tz` (the bridge has usually built it already, at idle). */
export function useCostIndex(tz: string): Index {
  return indexFor(useCostCube(), tz)
}

const idle = (fn: () => void): void => void (typeof requestIdleCallback === 'function' ? requestIdleCallback(fn, { timeout: 5_000 }) : setTimeout(fn, 0))

/** The snapshot key's engine part: the scope id, or the dev socket URL for the local engine (several local data dirs). */
const engineKey = (scope: string): string => (scope === 'local' ? (import.meta.env.VITE_THEUTH_URL ?? 'local') : scope)

type CubeBridge = {
  api: Api
  engine: string
  refs: number
  visibleRefs: number
  dirty: boolean
  trigger: (() => Promise<void>) | null
  refresh: (() => Promise<void>) | null
  prefetchLimits(): void
  stop(): void
}

const cubeBridges = new WeakMap<QueryClient, CubeBridge>()

function startCubeBridge(qc: QueryClient, api: Api, engine: string): CubeBridge {
  let live = true
  let limitsPrefetched = false
  const sim = costsSim()
  const entry: CubeBridge = {
    api,
    engine,
    refs: 0,
    visibleRefs: 0,
    dirty: false,
    trigger: null,
    refresh: null,
    prefetchLimits() {
      if (limitsPrefetched || sim === 'costs') return
      limitsPrefetched = true
      idle(() => {
        if (live) void qc.prefetchQuery({ queryKey: LIMITS_KEY, queryFn: () => api.usage_limits() })
      })
    },
    stop: () => {
      live = false
    },
  }
  const unsubCache = qc.getQueryCache().subscribe((e) => {
    if (e.type !== 'updated' || e.query.queryHash !== CUBE_HASH) return
    // The cube query's data is a `CostCube` (only this module writes it).
    const cube = e.query.state.data as CostCube | undefined
    if (cube?.cells.hour.length) idle(() => void indexFor(cube, defaultTz()))
  })
  if (sim === 'costs') {
    const now = Date.now()
    qc.setQueryData(CUBE_KEY, costsFixture(now))
    qc.setQueryData(LIMITS_KEY, limitsFixture(now))
    entry.stop = () => {
      live = false
      unsubCache()
    }
    return entry
  }
  if (sim === 'costs-file') {
    void fetch(import.meta.env.VITE_COSTS_FIXTURE_URL as string)
      .then((r) => r.json() as Promise<CostCube>)
      .then((c) => live && qc.setQueryData(CUBE_KEY, c))
    entry.stop = () => {
      live = false
      unsubCache()
    }
    return entry
  }
  let flight: Promise<void> | null = null
  let again = false
  let save: ReturnType<typeof setTimeout> | undefined
  const held = () => qc.getQueryData<CostCube>(CUBE_KEY)
  const persist = () => {
    clearTimeout(save)
    save = setTimeout(() => idle(() => void (held()?.epoch && saveCube(engine, held()!).catch(() => undefined))), 2_000)
  }
  const fetchCube = (): Promise<void> => {
    if (flight) {
      again = true
      return flight
    }
    const run = (async () => {
      try {
        const h = held()
        const answer = await api.cost_cube(h?.epoch ? { epoch: h.epoch, rev: h.rev } : null)
        const next = merge(held(), answer) ?? merge(undefined, await api.cost_cube(null))
        // An engine still building answers an empty full cube: keep what we hold (§3.3).
        if (!live || !next || next === held() || (answer.full && !answer.cells.hour.length && held()?.cells.hour.length)) return
        qc.setQueryData(CUBE_KEY, next)
        void qc.invalidateQueries({ queryKey: CALLS_KEY })
        persist()
      } catch {
        // An engine without the method (pre-160) or a dropped socket: keep the held cube; the next change retries.
      }
    })()
    flight = run
    // Cleared in a later microtask, so a fetch that fails synchronously never leaves `flight` set.
    void run.then(() => {
      flight = null
      if (again && live) {
        again = false
        if (entry.visibleRefs > 0) void fetchCube()
        else entry.dirty = true
      }
    })
    return run
  }
  // The page's refresh button: a fetch that starts after any one in flight, so it sees everything up to the click.
  entry.refresh = (): Promise<void> => (flight ?? Promise.resolve()).then(fetchCube)
  entry.trigger = fetchCube
  void loadCube(engine).then((disk) => {
    if (live && disk && !held()) qc.setQueryData(CUBE_KEY, disk)
    if (!live) return
    if (entry.visibleRefs > 0) void fetchCube()
    else entry.dirty = true
  })
  const offs = [
    on("agent.cost-cube@1", 'CostCubeChanged', (e) => {
      const h = held()
      if (!h || h.epoch !== e.epoch || e.rev > h.rev) {
        if (entry.visibleRefs > 0) void fetchCube()
        else entry.dirty = true
      }
    }),
    on("rpc.stream@1", 'Lagged', () => {
      if (entry.visibleRefs > 0) void fetchCube()
      else entry.dirty = true
    }),
  ]
  entry.stop = () => {
    live = false
    clearTimeout(save)
    entry.refresh = null
    entry.trigger = null
    unsubCache()
    for (const off of offs) off()
  }
  return entry
}

/**
 * The costs cube bridge (ref-counted per QueryClient): hydrates from IndexedDB, then `cost_cube(since)`; on
 * `CostCubeChanged` fetches one delta at a time while any consumer is visible (deferring hidden deltas until one is
 * shown again); persists 2 s after the last change, at idle. Indexes every cube the cache takes, at idle, so no page
 * render builds one. Safe to call from both the shell host (`CostsPrefetch`) and `CostsPage` (full-screen, pane, or
 * popout) without double-subscribing or double-fetching.
 */
export function useCostsBridge(visible = true): void {
  const api = useApi()
  const qc = useQueryClient()
  const engine = engineKey(useScope().id)
  const bridgeRef = useRef<CubeBridge | null>(null)
  useEffect(() => {
    let entry = cubeBridges.get(qc)
    if (!entry || entry.api !== api || entry.engine !== engine) {
      entry = startCubeBridge(qc, api, engine)
      cubeBridges.set(qc, entry)
    }
    entry.refs++
    bridgeRef.current = entry
    return () => {
      if (bridgeRef.current === entry) bridgeRef.current = null
      entry.refs--
      if (entry.refs <= 0) {
        entry.stop()
        if (cubeBridges.get(qc) === entry) cubeBridges.delete(qc)
      }
    }
  }, [api, qc, engine])
  useEffect(() => {
    const entry = bridgeRef.current
    if (!visible || !entry) return
    const wasHidden = entry.visibleRefs === 0
    entry.visibleRefs++
    if (wasHidden) {
      if (entry.dirty) {
        entry.dirty = false
        void entry.trigger?.()
      }
      entry.prefetchLimits()
    }
    return () => {
      entry.visibleRefs = Math.max(0, entry.visibleRefs - 1)
    }
  }, [api, qc, engine, visible])
}

/** Component wrapper for `useCostsBridge` (mounted by the shell and page popout windows). */
export function CostsPrefetch({ visible = true }: { visible?: boolean }) {
  useCostsBridge(visible)
  return null
}

/** How long the refresh button waits for the kicked limit pollers before reading the snapshot once more. */
const SETTLE_MS = 2_000

/**
 * The costs page's refresh: kicks the engine's limit pollers (`usage_limits_refresh`, `kick` false = skip; per-source
 * spacing applies engine-side), fetches the cube delta and refetches every active query the page shows — limits
 * snapshot, ledger pages, logins, providers — at once. Resolves when all have answered; one more limits read follows
 * after the kicked pollers had `SETTLE_MS`.
 */
export async function refreshCosts(qc: QueryClient, api: Pick<Api, 'usage_limits_refresh'>, kick: boolean): Promise<void> {
  const limits = () => qc.refetchQueries({ queryKey: LIMITS_KEY, type: 'active' })
  await Promise.all([
    kick ? api.usage_limits_refresh(null).catch(() => undefined) : undefined,
    cubeBridges.get(qc)?.refresh?.(),
    limits(),
    qc.refetchQueries({ queryKey: CALLS_KEY, type: 'active' }),
    qc.refetchQueries({ queryKey: queryKeys.logins, type: 'active' }),
    qc.refetchQueries({ queryKey: queryKeys.providers, type: 'active' }),
  ])
  if (kick) setTimeout(() => void limits(), SETTLE_MS)
}

/** `refreshCosts` bound to this engine (no kick under `?sim=costs` or on an engine without `usage_limits_refresh`). */
export function useRefreshCosts(): () => Promise<void> {
  const api = useApi()
  const qc = useQueryClient()
  const canKick = useQuerySupport(['usage_limits_refresh'])
  return useCallback(() => refreshCosts(qc, api, canKick && costsSim() !== 'costs'), [api, qc, canKick])
}

/**
 * `usage_limits()` every 15 s while the page is on screen (a memory read on the engine), and `usage_limits_refresh(null)`
 * when it comes on screen and every 60 s on screen to kick the pollers; nothing while the resident page is hidden.
 * `undefined` data = the engine cannot answer.
 */
export function useUsageLimits(onScreen = true) {
  const canQuery1 = useQuerySupport(["usage_limits"])
  const visible = useCostsVisible()
  const active = onScreen && visible
  const api = useApi()
  const sim = costsSim()
  useEffect(() => {
    if (sim === 'costs' || !active) return
    const kick = () => void (document.visibilityState === 'visible' && api.usage_limits_refresh(null).catch(() => undefined))
    kick()
    const t = setInterval(kick, 60_000)
    return () => clearInterval(t)
  }, [api, sim, active])
  return useQuery({
    enabled: canQuery1 && active,
    queryKey: LIMITS_KEY,
    queryFn: () => (sim === 'costs' ? limitsFixture(Date.now()) : api.usage_limits()),
    refetchInterval: active ? 15_000 : false,
    refetchOnWindowFocus: false,
    staleTime: 10_000,
    retry: false,
  })
}

/**
 * Lightweight `usage_limits()` read for chat views: shares `LIMITS_KEY`, is not gated on the Costs view,
 * keeps a 30 s stale time, and runs no 15 s polling loop (`ModelUsageChanged` invalidates it).
 * When `engine` names another mesh engine (not `selfId`), forwards through `engine_call` and leaves `data`
 * undefined if the remote engine lacks the RPC.
 */
export function useSubscriptionLimits(enabled = true, engine?: string | null, selfId = '') {
  const canLimits = useQuerySupport(['usage_limits'])
  const canEngineCall = useQuerySupport(['engine_call'])
  const api = useApi()
  const sim = costsSim()
  const remote = engine != null && engine !== '' && engine !== selfId
  return useQuery({
    enabled: enabled && (remote ? canEngineCall : canLimits),
    queryKey: remote ? [...LIMITS_KEY, engine] : LIMITS_KEY,
    queryFn: () =>
      remote
        ? forEngine(api, engine, selfId).usage_limits()
        : sim === 'costs'
          ? limitsFixture(Date.now())
          : api.usage_limits(),
    refetchInterval: false,
    refetchOnWindowFocus: false,
    staleTime: 30_000,
    retry: false,
  })
}

/** The ledger: newest-first keyset pages of `query` (its `before` is the page cursor); previous rows stay while the next arrive. */
export function useCostCalls(query: Omit<CostCallsQuery, 'before'>, enabled = true) {
  const canQuery2 = useQuerySupport(["cost_calls"])
  const visible = useCostsVisible()
  const api = useApi()
  const qc = useQueryClient()
  const sim = costsSim()
  return useInfiniteQuery({
    enabled: canQuery2 && enabled && visible,
    queryKey: [...CALLS_KEY, query],
    queryFn: ({ pageParam }): Promise<CostCallsPage> => {
      const q = { ...query, before: pageParam }
      return sim === 'costs' ? Promise.resolve(costCallsFixture(qc.getQueryData<CostCube>(CUBE_KEY) ?? emptyHeld(), q)) : api.cost_calls(q)
    },
    initialPageParam: null as CostCallsQuery['before'],
    getNextPageParam: (p: CostCallsPage) => p.next,
    placeholderData: keepPreviousData,
    refetchOnWindowFocus: false,
    staleTime: 15_000,
    retry: false,
  })
}
