// 42 §8.1 / §8.4: mobile push notification token lifecycle, per-engine registration,
// IDB persistence, and zero-metadata tap / foreground multi-engine auto-switch.

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { type StoreApi, type UseBoundStore, create } from 'zustand'
import { isMobile } from '@/lib/platform'
import { LOCAL, useEngines } from '@/link/engines'
import { idbGet, idbPut } from '@/link/idb'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import type { PushRegistration as RpcPushRegistration } from '@/rpc/bindings/method.nodes.input'
import { type RpcClient, RpcError } from '@/rpc/client'
import { type Discovery, UnsupportedCapability, ready, supports } from '@/rpc/discovery'
import { scope } from '@/store/engine-scope'

export const PUSH_CATEGORY_RESPONSE_READY = 'theuth.response_ready'
export const PUSH_CATEGORY_NEEDS_YOU = 'theuth.needs_you'
export const PUSH_CATEGORY_TURN_FAILED = 'theuth.turn_failed'

export const PUSH_ACTION_READ_ALOUD = 'theuth.read_aloud'
export const PUSH_ACTION_CALL_ME = 'theuth.call_me'
export const PUSH_ACTION_DEFAULT = 'default'

export type PushTapPayload = {
  action?: string
  category?: string
  session?: string
  turn?: string
  attention?: string
  engine?: string
  kind?: string
  task?: string
  routine?: string
  route?: string
}

export type PushActionHandler = (payload: PushTapPayload) => void | Promise<void>

export type PushRegistration = {
  family: 1 | 2
  token: string
  app: string
  sandbox: boolean
}

export type PushState = {
  enabled: boolean
  relay_push: boolean
}

export type PushStatusPayload = {
  supported: boolean
  permission: 'granted' | 'denied' | 'prompt' | 'unknown'
  registered: boolean
  token: PushRegistration | null
}

export type PushStore = {
  /** Platform token; null = unavailable/denied; undefined = not yet queried. */
  reg: PushRegistration | null | undefined
  /** User's device-local Notifications switch (persisted in IDB `link` store `identity` under key `'push:prefs'`). */
  off: boolean
  /** Whether this device receives turn-finished pushes (persisted in `'push:prefs'`, default true). */
  turns: boolean
  /** Per-engine registration outcome keyed by engineId. */
  states: Record<string, PushState | 'unsupported'>
  /** Last registered hash(reg, off, turns) per engineId, persisted in IDB `identity` under `'push:hashes'`. */
  hashes: Record<string, string>
}

const PREFS_KEY = 'push:prefs'
const HASHES_KEY = 'push:hashes'
const FOREGROUND_SCAN_GAP_MS = 5_000
const ALERT_WINDOW_SLACK_MS = 5_000

type PersistedPrefs = { off: boolean; turns?: boolean }

export const usePush: UseBoundStore<StoreApi<PushStore>> = create<PushStore>()(() => ({
  reg: undefined,
  off: false,
  turns: true,
  states: {},
  hashes: {},
}))

let hydrating: Promise<void> | undefined
let listenersReady: Promise<void> | undefined
let primeInFlight: Promise<void> | undefined
let unlistenToken: (() => void) | undefined
let unlistenTapped: (() => void) | undefined
let hiddenAt = 0
let lastTargetedTapAt = 0
let scanInFlight: Promise<void> | undefined
let actionHandler: PushActionHandler | undefined
let pendingTapAction: PushTapPayload | undefined

function nonEmptyField(v: unknown): string | undefined {
  if (typeof v === 'string') {
    const t = v.trim()
    return t.length > 0 ? t : undefined
  }
  if (typeof v === 'number' && Number.isFinite(v)) {
    return String(v)
  }
  return undefined
}

/** Parse a raw `push-tapped` Tauri event payload without unsafe casts. */
export function parsePushTapPayload(raw: unknown): PushTapPayload {
  if (typeof raw !== 'object' || raw === null) return {}
  const rec = raw as Record<string, unknown>
  const out: PushTapPayload = {}
  const action = nonEmptyField(rec.action)
  const category = nonEmptyField(rec.category)
  const session = nonEmptyField(rec.session)
  const turn = nonEmptyField(rec.turn)
  const attention = nonEmptyField(rec.attention)
  const engine = nonEmptyField(rec.engine)
  const kind = nonEmptyField(rec.kind)
  const task = nonEmptyField(rec.task)
  const routine = nonEmptyField(rec.routine) ?? nonEmptyField(rec.schedule)
  const route = nonEmptyField(rec.route)
  if (action !== undefined) out.action = action
  if (category !== undefined) out.category = category
  if (session !== undefined) out.session = session
  if (turn !== undefined) out.turn = turn
  if (attention !== undefined) out.attention = attention
  if (engine !== undefined) out.engine = engine
  if (kind !== undefined) out.kind = kind
  if (task !== undefined) out.task = task
  if (routine !== undefined) out.routine = routine
  if (route !== undefined) out.route = route
  return out
}

function hasActionOrMetadata(payload: PushTapPayload): boolean {
  return Boolean(
    (payload.action && payload.action !== PUSH_ACTION_DEFAULT) ||
      payload.session ||
      payload.engine ||
      payload.attention ||
      payload.kind ||
      payload.task ||
      payload.routine ||
      payload.route,
  )
}

function dispatchPushTap(payload: PushTapPayload): void {
  if (!hasActionOrMetadata(payload)) {
    void scanAndSwitchOnForeground()
    return
  }
  lastTargetedTapAt = Date.now()
  if (actionHandler) {
    void Promise.resolve(actionHandler(payload)).catch(() => undefined)
  } else {
    pendingTapAction = payload
  }
}

/**
 * Register the app-level handler for rich push notification taps and actions
 * (`theuth.read_aloud`, `theuth.call_me`, and session-targeted default taps).
 * Immediately flushes any rich action buffered during cold start.
 */
export function registerPushActionHandler(handler: PushActionHandler): () => void {
  actionHandler = handler
  if (pendingTapAction) {
    const queued = pendingTapAction
    pendingTapAction = undefined
    void Promise.resolve(handler(queued)).catch(() => undefined)
  }
  return () => {
    if (actionHandler === handler) actionHandler = undefined
  }
}

/** Canonical hash for deduplicating `device_push_register` calls per engine. */
export function pushHash(off: boolean, reg: PushRegistration | null | undefined, turns = true): string {
  const eff = off ? null : (reg ?? null)
  return JSON.stringify([off, eff?.family, eff?.token, eff?.app, eff?.sandbox, off ? null : turns])
}

function isMethodNotFound(e: unknown): boolean {
  if (e instanceof UnsupportedCapability) return true
  if (e instanceof RpcError && e.code === -32601) return true
  return typeof e === 'object' && e !== null && 'code' in e && (e as { code?: unknown }).code === -32601
}

/** Load device-local push preferences and per-engine registration hashes from IDB `identity` once. */
export function hydratePushPrefs(): Promise<void> {
  hydrating ??= (async () => {
    const [prefs, hashes] = await Promise.all([
      idbGet<PersistedPrefs>('identity', PREFS_KEY).catch(() => undefined),
      idbGet<Record<string, string>>('identity', HASHES_KEY).catch(() => undefined),
    ])
    usePush.setState((s) => ({
      off: typeof prefs?.off === 'boolean' ? prefs.off : s.off,
      turns: typeof prefs?.turns === 'boolean' ? prefs.turns : s.turns,
      hashes: hashes && typeof hashes === 'object' ? { ...hashes, ...s.hashes } : s.hashes,
    }))
    const { off, turns } = usePush.getState()
    if (off || !turns) {
      void syncAllOpenEngines()
    }
  })()
  return hydrating
}

/** Query the native shell's current push support/permission/registration status. */
export async function pushStatus(): Promise<PushStatusPayload | null> {
  if (!isMobile()) return null
  return invoke<PushStatusPayload>('plugin:push|status').catch(() => null)
}

function ensureListeners(): Promise<void> {
  listenersReady ??= (async () => {
    unlistenToken = await listen<PushRegistration>('push-token', (e) => {
      if (usePush.getState().off) return
      usePush.setState({ reg: e.payload })
      void syncAllOpenEngines()
    })
    unlistenTapped = await listen<unknown>('push-tapped', (e) => {
      dispatchPushTap(parsePushTapPayload(e?.payload))
    })
    await invoke<void>('plugin:push|ready').catch(() => undefined)
  })().catch((err) => {
    listenersReady = undefined
    throw err
  })
  return listenersReady
}

/**
 * Attach `push-token` and `push-tapped` listeners and signal `plugin:push|ready` so any
 * cold-launch notification tap buffered natively flushes even when token registration is
 * disabled (`off`) or before remote pairing completes. Idempotent.
 */
export function ensurePushListeners(): Promise<void> {
  if (!isMobile()) return Promise.resolve()
  return ensureListeners()
}

/**
 * Mobile push bootstrap (42 §8.1): installs `push-token` and `push-tapped` listeners
 * BEFORE invoking `plugin:push|register`, checks `plugin:push|status` for support/denial,
 * then syncs all currently open paired engines. Concurrent invocations coalesce onto the
 * active in-flight promise.
 */
export function primePush(): Promise<void> {
  if (!isMobile()) return Promise.resolve()
  if (primeInFlight) return primeInFlight
  primeInFlight = (async () => {
    await ensureListeners()
    if (usePush.getState().off) return
    const status = await pushStatus()
    if (status && (!status.supported || status.permission === 'denied')) {
      usePush.setState({ reg: null })
      await syncAllOpenEngines()
      return
    }
    const before = usePush.getState().reg
    const reg = await invoke<PushRegistration | null>('plugin:push|register').catch(() => null)
    if (usePush.getState().off) return
    if (reg !== null) {
      usePush.setState({ reg })
    } else if (usePush.getState().reg === before) {
      // Only write `null` if a `push-token` event did not already deliver a fresh token mid-invoke.
      usePush.setState({ reg: null })
    }
    await syncAllOpenEngines()
  })().finally(() => {
    primeInFlight = undefined
  })
  return primeInFlight
}

/**
 * Toggle device-local push notifications (Settings › This <device> › Notifications, 42 §8.3).
 * Turning off unregisters from the OS and sends `device_push_register(null)` to every open paired engine.
 * Turning on registers via `tauri-plugin-push` (which requests OS permission natively) and syncs open engines.
 */
export async function setPushEnabled(on: boolean): Promise<void> {
  const { turns } = usePush.getState()
  if (!on) {
    usePush.setState({ off: true, reg: null })
    await idbPut('identity', PREFS_KEY, { off: true, turns } satisfies PersistedPrefs).catch(() => undefined)
    if (isMobile()) {
      await invoke<void>('plugin:push|unregister').catch(() => undefined)
      await syncAllOpenEngines()
    }
    return
  }
  usePush.setState({ off: false })
  await idbPut('identity', PREFS_KEY, { off: false, turns } satisfies PersistedPrefs).catch(() => undefined)
  if (isMobile()) {
    await primePush()
  }
}

/**
 * Toggle turn-finished push notifications for this device.
 * Persists in `'push:prefs'` and re-registers with every open paired engine.
 */
export async function setPushTurns(turns: boolean): Promise<void> {
  const { off } = usePush.getState()
  usePush.setState({ turns })
  await idbPut('identity', PREFS_KEY, { off, turns } satisfies PersistedPrefs).catch(() => undefined)
  if (isMobile()) {
    await syncAllOpenEngines()
  }
}

/**
 * Register (or clear) this device's push token with one paired remote engine (42 §8.1).
 * Explicitly skips `LOCAL`, guards on discovery support, deduplicates via `pushHash`,
 * and degrades silently to `'unsupported'` on older engines.
 */
export async function syncEnginePush(
  engineId: string,
  client: RpcClient,
  discovery: Discovery,
  force = false,
): Promise<void> {
  if (engineId === LOCAL || !isMobile()) return
  if (!ready(discovery)) return
  if (!supports(discovery, { methods: ['device_push_register'] })) {
    usePush.setState((s) =>
      s.states[engineId] === 'unsupported' ? s : { states: { ...s.states, [engineId]: 'unsupported' } },
    )
    return
  }
  const { off, turns, reg, hashes, states } = usePush.getState()
  // Wait for `primePush()` to resolve the platform token before registering when enabled.
  if (!off && reg === undefined) return
  const payload: RpcPushRegistration | null = off || !reg ? null : { ...reg, turns }
  const hash = pushHash(off, reg, turns)
  if (!force && hashes[engineId] === hash && states[engineId] !== undefined) return
  try {
    const state = await client.call<PushState>('device_push_register', [payload])
    const nextHashes = { ...usePush.getState().hashes, [engineId]: hash }
    usePush.setState((s) => ({
      states: { ...s.states, [engineId]: state },
      hashes: nextHashes,
    }))
    void idbPut('identity', HASHES_KEY, nextHashes).catch(() => undefined)
  } catch (e) {
    if (isMethodNotFound(e)) {
      usePush.setState((s) => ({
        states: { ...s.states, [engineId]: 'unsupported' },
      }))
    }
  }
}

/** Sync push registration across all currently open paired non-`LOCAL` scopes. */
export async function syncAllOpenEngines(force = false): Promise<void> {
  if (!isMobile()) return
  const engines = useEngines.getState().engines
  const tasks: Promise<void>[] = []
  for (const h of engines) {
    if (h.id === LOCAL || h.pairedAt === 0) continue
    const { client, state, discovery } = scope(h.id).connection.getState()
    if (client && state === 'open' && ready(discovery)) {
      tasks.push(syncEnginePush(h.id, client, discovery, force))
    }
  }
  await Promise.all(tasks)
}

/**
 * 42 §8.4: Zero-metadata tap-to-open and foreground alert scan.
 * Queries `attention_list` on each open paired remote scope; if the active engine is `LOCAL`
 * (or has no fresh alert) and exactly one paired remote engine has a fresh alert, switches to it.
 */
export function scanAndSwitchOnForeground(): Promise<void> {
  if (scanInFlight) return scanInFlight
  scanInFlight = (async () => {
    const engines = useEngines.getState().engines.filter((h) => h.id !== LOCAL && h.pairedAt > 0)
    if (engines.length === 0) return
    const since = hiddenAt > 0 ? hiddenAt - ALERT_WINDOW_SLACK_MS : 0
    const checks = await Promise.all(
      engines.map(async (h) => {
        const { api, client, state, discovery } = scope(h.id).connection.getState()
        if (state !== 'open' || !ready(discovery)) return null
        if (!supports(discovery, { methods: ['attention_list'] })) return null
        const items = api
          ? await api.attention_list().catch(() => null)
          : client
            ? await client.call<AttentionItem[]>('attention_list', []).catch(() => null)
            : null
        if (!Array.isArray(items)) return null
        const hasFresh = items.some((item) => item.alert !== null && item.alert !== undefined && (since === 0 || item.alert.at_ms >= since))
        return hasFresh ? h.id : null
      }),
    )
    const freshIds = checks.filter((id): id is string => id !== null)
    // Never yank the active engine away from an explicit push notification tap that just ran.
    if (lastTargetedTapAt > 0 && Date.now() - lastTargetedTapAt < FOREGROUND_SCAN_GAP_MS) {
      return
    }
    const active = useEngines.getState().active
    const activeHasFresh = active !== LOCAL && freshIds.includes(active)
    if ((active === LOCAL || !activeHasFresh) && freshIds.length === 1) {
      useEngines.getState().setActive(freshIds[0]!)
    }
  })().finally(() => {
    scanInFlight = undefined
  })
  return scanInFlight
}

/**
 * Tracks mobile background/foreground transitions and triggers `scanAndSwitchOnForeground()`
 * when returning to `'visible'` after a hidden gap longer than 5 seconds (42 §8.4).
 */
export function installPushForegroundWatcher(): () => void {
  if (typeof document === 'undefined' || !isMobile()) return () => {}
  const onVisibility = () => {
    if (document.visibilityState === 'hidden') {
      hiddenAt = Date.now()
    } else if (document.visibilityState === 'visible' && hiddenAt > 0 && Date.now() - hiddenAt > FOREGROUND_SCAN_GAP_MS) {
      void scanAndSwitchOnForeground()
    }
  }
  document.addEventListener('visibilitychange', onVisibility)
  return () => document.removeEventListener('visibilitychange', onVisibility)
}

/** Test-only helper to set the last-hidden timestamp. */
export function _setHiddenAtForTest(ts: number): void {
  hiddenAt = ts
}

/** Test-only reset of module state and Zustand store. */
export function _resetPushForTest(): void {
  hydrating = undefined
  listenersReady = undefined
  primeInFlight = undefined
  unlistenToken?.()
  unlistenToken = undefined
  unlistenTapped?.()
  unlistenTapped = undefined
  hiddenAt = 0
  lastTargetedTapAt = 0
  scanInFlight = undefined
  actionHandler = undefined
  pendingTapAction = undefined
  usePush.setState({ reg: undefined, off: false, turns: true, states: {}, hashes: {} })
}
