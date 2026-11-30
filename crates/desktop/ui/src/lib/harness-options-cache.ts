// Persisted cache of each external ACP harness's last-seen `harness_options` (`ConfigOption[]`), keyed by harness
// name. Populated whenever a live harness session resolves `harness_options` or `set_harness_option`, and read by
// new-chat drafts so the model/effort picker can list the harness's options before a session exists.

import { create } from 'zustand'
import type { ConfigOption } from '@/rpc/bindings/method.agent.output'
import { harnessGroups } from './harness-options'

export const HARNESS_OPTIONS_CACHE_KEY = 'harness-options-cache'

type CacheMap = Record<string, ConfigOption[]>

type Store = {
  by: CacheMap
  set(harness: string, options: readonly ConfigOption[]): void
  clear(harness?: string): void
}

function isConfigOption(x: unknown): x is ConfigOption {
  if (!x || typeof x !== 'object') return false
  const o = x as Record<string, unknown>
  return (
    typeof o.id === 'string' &&
    typeof o.name === 'string' &&
    typeof o.current === 'string' &&
    Array.isArray(o.options)
  )
}

export function loadHarnessOptionsCache(): CacheMap {
  try {
    const raw = JSON.parse(localStorage.getItem(HARNESS_OPTIONS_CACHE_KEY) ?? '{}') as unknown
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {}
    const by: CacheMap = {}
    for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
      const key = k.trim()
      if (!key || !Array.isArray(v)) continue
      const valid = v.filter(isConfigOption)
      if (valid.length > 0) by[key] = valid
    }
    return by
  } catch {
    return {}
  }
}

function save(by: CacheMap): void {
  try {
    localStorage.setItem(HARNESS_OPTIONS_CACHE_KEY, JSON.stringify(by))
  } catch {
    // Storage full or disabled: keep the cache in memory for this run.
  }
}

export const useHarnessOptionsCache = create<Store>()((set, get) => ({
  by: loadHarnessOptionsCache(),
  set(harness, options) {
    const key = harness.trim()
    if (!key || options.length === 0) return
    const by = { ...get().by, [key]: [...options] }
    save(by)
    set({ by })
  },
  clear(harness) {
    if (harness === undefined) {
      save({})
      set({ by: {} })
      return
    }
    const key = harness.trim()
    if (!(key in get().by)) return
    const { [key]: _, ...by } = get().by
    save(by)
    set({ by })
  },
}))

if (typeof window !== 'undefined') {
  window.addEventListener('storage', (e) => {
    if (e.key === HARNESS_OPTIONS_CACHE_KEY || e.key === null) {
      useHarnessOptionsCache.setState({ by: loadHarnessOptionsCache() })
    }
  })
}

/** Record the latest `ConfigOption[]` returned for `harness`; ignores empty lists or blank harness names. */
export function rememberHarnessOptions(
  harness: string | null | undefined,
  options: readonly ConfigOption[] | null | undefined,
): void {
  if (!harness || !options || options.length === 0) return
  useHarnessOptionsCache.getState().set(harness, options)
}

/** Read the last-seen `ConfigOption[]` cached for `harness`, or `null` when none are cached yet. */
export function getCachedHarnessOptions(harness: string | null | undefined): ConfigOption[] | null {
  const key = harness?.trim()
  if (!key) return null
  return useHarnessOptionsCache.getState().by[key] ?? null
}

/**
 * Filter a draft pick against a harness's cached options so native catalog model IDs or unsupported effort levels
 * never leak to the harness. Only exact option values present in the cached `model` / `thought_level` groups pass.
 */
export function sanitizeHarnessPick(
  harness: string | null | undefined,
  pick: { model: string | null; effort: string | null },
  options?: readonly ConfigOption[] | null,
): { model: string | null; effort: string | null } {
  const cached = options !== undefined ? options : getCachedHarnessOptions(harness)
  if (!cached || cached.length === 0) return { model: null, effort: null }
  const { model: modelOpt, effort: effortOpt } = harnessGroups(cached)
  const model = pick.model && modelOpt?.options.some((v) => v.value === pick.model) ? pick.model : null
  const effort = pick.effort && effortOpt?.options.some((v) => v.value === pick.effort) ? pick.effort : null
  return { model, effort }
}
