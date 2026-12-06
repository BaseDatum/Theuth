// The user's preferred time zones for time cards (`show_time`), and the device zone.
//
// ALL storage lives in this file, behind `usePreferredZones()`. The list is the owner-wide engine setting
// (`timezones_get` / `timezones_set`, replicated across the mesh); localStorage under `theuth.timezones` is its offline
// cache, so the first render is instant and an engine without the methods keeps working from the cache alone.
// `getZones`/`setZones`/`syncZones`/`subscribeZones` below are the whole storage layer: no card or settings block touches storage or the RPC.
import { useCallback, useEffect, useSyncExternalStore } from 'react'
import type { Api } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'

const KEY = 'theuth.timezones'
export const MAX_ZONES = 6
const DEFAULT: readonly string[] = ['UTC']

/** `Intl.supportedValuesOf` lists ICU's canonical names (`Asia/Calcutta`), not the ones people type; these are offered as well. */
const COMMON_ALIASES = ['Asia/Kolkata', 'Asia/Kathmandu', 'Asia/Ho_Chi_Minh', 'Asia/Yangon', 'Europe/Kyiv', 'America/Nuuk', 'Pacific/Kanton']
const resolves = (z: string): boolean => {
  try {
    new Intl.DateTimeFormat('en', { timeZone: z })
    return true
  } catch {
    return false
  }
}

let names: string[] | null = null
/** Every IANA zone this runtime knows, plus `UTC` (which `Intl.supportedValuesOf` omits) and common aliases, sorted. */
export function zoneNames(): string[] {
  if (!names) names = [...new Set([...Intl.supportedValuesOf('timeZone'), 'UTC', ...COMMON_ALIASES.filter(resolves)])].sort()
  return names
}
let valid: Set<string> | null = null
/** A listed name, or another spelling of a zone the runtime resolves (`Asia/Kolkata`); never an offset or free text. */
export const isZone = (z: unknown): z is string =>
  typeof z === 'string' && ((valid ??= new Set(zoneNames())).has(z) || (/^[A-Za-z]+(\/[A-Za-z0-9_+-]+)+$/.test(z) && resolves(z)))

/** The device's own zone: always shown as `Local` by the cards, never stored. */
export const deviceZone = (): string => Intl.DateTimeFormat().resolvedOptions().timeZone

const clean = (list: unknown[]): string[] => [...new Set(list.filter(isZone))].slice(0, MAX_ZONES)

const isDefault = (list: readonly string[]): boolean => list.length === 1 && list[0] === DEFAULT[0]

let cachedRaw: string | null | undefined
let cached: string[] = [...DEFAULT]
/** The cached list, referentially stable until the stored text changes (so it is a valid `useSyncExternalStore` snapshot). */
export function getZones(): string[] {
  const raw = globalThis.localStorage?.getItem(KEY) ?? null
  if (raw === cachedRaw) return cached
  cachedRaw = raw
  let next = [...DEFAULT]
  if (raw !== null) {
    try {
      const parsed: unknown = JSON.parse(raw)
      if (Array.isArray(parsed)) next = clean(parsed)
    } catch {
      // unreadable: the default
    }
  }
  cached = next
  return cached
}

const listeners = new Set<() => void>()
const notify = () => {
  for (const l of [...listeners]) l()
}

/** Store `list` in the cache and tell every subscriber in this window (other tabs get the `storage` event). */
function write(list: string[]): void {
  globalThis.localStorage?.setItem(KEY, JSON.stringify(list))
  notify()
}

/** Adopt the engine's list: only a real change touches the cache and wakes subscribers. */
function adopt(list: string[]): void {
  const raw = JSON.stringify(list)
  if (globalThis.localStorage?.getItem(KEY) === raw) return
  write(list)
}

/** Bumped by every local save: an engine answer that started before the latest save is stale and is dropped. */
let edits = 0

/**
 * Validate, dedupe, cap at `MAX_ZONES`, update the cache and subscribers at once, then (given the connected `api`) store
 * it on the engine and adopt the cleaned list it returns. Offline or failing, the cache value stays; this never rejects.
 */
export async function setZones(zones: readonly string[], api: Api | null = null): Promise<void> {
  const list = clean([...zones])
  const mine = ++edits
  write(list)
  if (!api) return
  try {
    const stored = await api.timezones_set(list)
    if (mine === edits) adopt(clean(stored.zones))
  } catch {
    // offline: the cache keeps the value
  }
}

async function sync(api: Api): Promise<void> {
  const started = edits
  try {
    let list = clean((await api.timezones_get()).zones)
    if (edits !== started) return
    if (isDefault(list)) {
      // One-time migration: an engine still at the default takes this device's earlier list. Once it holds one, this never runs again.
      const local = getZones()
      if (local.length > 0 && !isDefault(local)) {
        const stored = await api.timezones_set(local)
        if (edits !== started) return
        list = clean(stored.zones)
      }
    }
    adopt(list)
  } catch {
    // offline or the method is missing: the cache stands
  }
}

const syncing = new WeakMap<Api, Promise<void>>()
/** Fetch the engine's list and adopt it (migrating this device's list when the engine has none); concurrent calls share one fetch. Never rejects. */
export function syncZones(api: Api): Promise<void> {
  let p = syncing.get(api)
  if (!p) {
    p = sync(api).finally(() => syncing.delete(api))
    syncing.set(api, p)
  }
  return p
}

/** Calls `cb` on a change made here or in another tab. */
export function subscribeZones(cb: () => void): () => void {
  listeners.add(cb)
  const onStorage = (e: StorageEvent) => {
    if (e.key === KEY || e.key === null) cb()
  }
  globalThis.addEventListener?.('storage', onStorage)
  return () => {
    listeners.delete(cb)
    globalThis.removeEventListener?.('storage', onStorage)
  }
}

/**
 * `zones`: the preferred IANA names (default `['UTC']`); `local`: the device zone, appended by the caller as `Local`.
 * On an engine with `timezones_get`/`timezones_set` the list is fetched on mount and on every window focus (that is how
 * another device's change arrives) and `setZones` saves through the engine; otherwise it is the cache alone.
 */
export function usePreferredZones(): { zones: string[]; setZones: (zones: readonly string[]) => Promise<void>; local: string } {
  const zones = useSyncExternalStore(subscribeZones, getZones, getZones)
  const conn = useConnection((s) => s.api)
  const supported = useQuerySupport(['timezones_get', 'timezones_set'])
  const api = supported ? conn : null
  useEffect(() => {
    if (!api) return
    const pull = () => void syncZones(api)
    pull()
    globalThis.addEventListener?.('focus', pull)
    return () => globalThis.removeEventListener?.('focus', pull)
  }, [api])
  const save = useCallback((next: readonly string[]) => setZones(next, api), [api])
  return { zones, setZones: save, local: deviceZone() }
}
