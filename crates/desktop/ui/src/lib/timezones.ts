// The user's preferred time zones for time cards (`show_time`), and the device zone.
//
// ALL storage lives in this file, behind `usePreferredZones()`. Today the list is kept in localStorage on this device;
// it is meant to move to the synced config key `ui.timezones` once the engine has a write path for it. That switch
// replaces `read`/`write`/`subscribeZones` below and nothing else: no card or settings block touches storage.
import { useSyncExternalStore } from 'react'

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

let cachedRaw: string | null | undefined
let cached: string[] = [...DEFAULT]
/** The stored list, referentially stable until the stored text changes (so it is a valid `useSyncExternalStore` snapshot). */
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

/** Validate, dedupe, cap at `MAX_ZONES`, store, and tell every subscriber in this window (other tabs get the `storage` event). */
export function setZones(zones: readonly string[]): void {
  globalThis.localStorage?.setItem(KEY, JSON.stringify(clean([...zones])))
  for (const l of [...listeners]) l()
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

/** `zones`: the preferred IANA names (default `['UTC']`); `local`: the device zone, appended by the caller as `Local`. */
export function usePreferredZones(): { zones: string[]; setZones: typeof setZones; local: string } {
  const zones = useSyncExternalStore(subscribeZones, getZones, getZones)
  return { zones, setZones, local: deviceZone() }
}
