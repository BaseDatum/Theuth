// 42 §8.1 / §8.4: mobile push notification token lifecycle, per-engine registration,
// IDB persistence, and zero-metadata tap / foreground multi-engine auto-switch.

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { isPermissionGranted } from '@tauri-apps/plugin-notification'
import { type StoreApi, type UseBoundStore, create } from 'zustand'
import { primeNotifications } from '@/lib/os-notify'
import { isMobile } from '@/lib/platform'
import { LOCAL, useEngines } from '@/link/engines'
import { idbGet, idbPut } from '@/link/idb'
import type { MethodMap } from '@/rpc/bindings/client'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { type RpcClient, RpcError } from '@/rpc/client'
import { type Discovery, UnsupportedCapability, ready, supports } from '@/rpc/discovery'
import { scope } from '@/store/engine-scope'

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
  /** Per-engine registration outcome keyed by engineId. */
  states: Record<string, PushState | 'unsupported'>
  /** Last registered hash(reg, off) per engineId, persisted in IDB `identity` under `'push:hashes'`. */
  hashes: Record<string, string>
}

const PREFS_KEY = 'push:prefs'
const HASHES_KEY = 'push:hashes'
const DEVICE_PUSH_REGISTER = 'device_push_register' as keyof MethodMap
const FOREGROUND_SCAN_GAP_MS = 5_000
const ALERT_WINDOW_SLACK_MS = 5_000

type PersistedPrefs = { off: boolean }

export const usePush: UseBoundStore<StoreApi<PushStore>> = create<PushStore>()(() => ({
  reg: undefined,
  off: false,
  states: {},
  hashes: {},
}))

let hydrating: Promise<void> | undefined
let listenersReady: Promise<void> | undefined
let primeInFlight: Promise<void> | undefined
let unlistenToken: (() => void) | undefined
let unlistenTapped: (() => void) | undefined
let hiddenAt = 0
let scanInFlight: Promise<void> | undefined

/** Canonical hash for deduplicating `device_push_register` calls per engine. */
export function pushHash(off: boolean, reg: PushRegistration | null | undefined): string {
  const eff = off ? null : (reg ?? null)
  return JSON.stringify([off, eff?.family, eff?.token, eff?.app, eff?.sandbox])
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
      hashes: hashes && typeof hashes === 'object' ? { ...hashes, ...s.hashes } : s.hashes,
    }))
    if (usePush.getState().off) {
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
    unlistenTapped = await listen('push-tapped', () => {
      void scanAndSwitchOnForeground()
    })
    await invoke<void>('plugin:push|ready').catch(() => undefined)
  })().catch((err) => {
    listenersReady = undefined
    throw err
  })
  return listenersReady
}

/**
 * Mobile push bootstrap (42 §8.1): installs `push-token` and `push-tapped` listeners
 * BEFORE invoking `plugin:push|register`, then syncs all currently open paired engines.
 * Concurrent invocations coalesce onto the active in-flight promise.
 */
export function primePush(): Promise<void> {
  if (!isMobile()) return Promise.resolve()
  if (primeInFlight) return primeInFlight
  primeInFlight = (async () => {
    await ensureListeners()
    if (usePush.getState().off) return
    const granted = await isPermissionGranted().catch(() => false)
    if (!granted) {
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
 * Turning on prompts for OS permission (and creates Android channels), registers, and syncs open engines.
 */
export async function setPushEnabled(on: boolean): Promise<void> {
  if (!on) {
    usePush.setState({ off: true, reg: null })
    await idbPut('identity', PREFS_KEY, { off: true } satisfies PersistedPrefs).catch(() => undefined)
    if (isMobile()) {
      await invoke<void>('plugin:push|unregister').catch(() => undefined)
      await syncAllOpenEngines()
    }
    return
  }
  usePush.setState({ off: false })
  await idbPut('identity', PREFS_KEY, { off: false } satisfies PersistedPrefs).catch(() => undefined)
  if (isMobile()) {
    await primeNotifications()
    await primePush()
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
  if (!supports(discovery, { methods: [DEVICE_PUSH_REGISTER] })) {
    usePush.setState((s) =>
      s.states[engineId] === 'unsupported' ? s : { states: { ...s.states, [engineId]: 'unsupported' } },
    )
    return
  }
  const { off, reg, hashes, states } = usePush.getState()
  // Wait for `primePush()` to resolve the platform token before registering when enabled.
  if (!off && reg === undefined) return
  const payload: PushRegistration | null = off ? null : (reg ?? null)
  const hash = pushHash(off, reg)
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
  scanInFlight = undefined
  usePush.setState({ reg: undefined, off: false, states: {}, hashes: {} })
}
