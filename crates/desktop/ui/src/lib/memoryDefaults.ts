import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useQuery } from '@tanstack/react-query'
import { useApi } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { EndlessConfig, MemoryDefaults, MemoryMode } from '@/rpc/bindings/method.agent.output'
import { useConnection } from '@/store/connection'

export type { MemoryDefaults, MemoryMode }

/** Exact one-word UI labels for every context mode. Wire values stay `epochs | endless | log`. */
export const MEMORY_MODES: readonly (readonly [MemoryMode, string])[] = [
  ['epochs', 'Epochs'],
  ['endless', 'Fractal'],
  ['log', 'Log'],
]

export const MEMORY_MODE_LABELS: Record<MemoryMode, string> = {
  epochs: 'Epochs',
  endless: 'Fractal',
  log: 'Log',
}

/** Engine defaults when neither `agent.memory_default` nor legacy `agent.endless.default_*` is set. */
export const DEFAULT_MEMORY_DEFAULTS: MemoryDefaults = {
  chat: 'epochs',
  desk: 'endless',
  meeting: 'epochs',
}

export const memoryDefaultsQueryKeys = {
  defaults: ['memory-defaults'] as const,
  legacy: ['memory-defaults', 'legacy'] as const,
}

/** Map legacy `agent.endless.default_*` booleans into 3-way `MemoryDefaults`. */
export function defaultsFromEndless(cfg: Pick<EndlessConfig, 'default_chat' | 'default_desk' | 'default_meeting'>): MemoryDefaults {
  return {
    chat: cfg.default_chat ? 'endless' : 'epochs',
    desk: cfg.default_desk ? 'endless' : 'epochs',
    meeting: cfg.default_meeting ? 'endless' : 'epochs',
  }
}

export interface MemoryDefaultsResult {
  data?: MemoryDefaults
  legacy: boolean
  isLoading: boolean
  isError: boolean
  error: Error | null
}

/**
 * Read per-kind context mode defaults (`memory_defaults_get`).
 * On older engines without `memory_defaults_get`, falls back to `endless_settings_get` booleans with `legacy: true`.
 */
export function useMemoryDefaults(enabled = true): MemoryDefaultsResult {
  const api = useApi()
  const hasMethod = typeof api.memory_defaults_get === 'function'
  const canNative = useQuerySupport(['memory_defaults_get']) && hasMethod
  const canEndless = useQuerySupport(['endless_settings_get']) && typeof api.endless_settings_get === 'function'

  const native = useQuery({
    enabled: enabled && canNative,
    queryKey: memoryDefaultsQueryKeys.defaults,
    queryFn: () => {
      if (typeof api.memory_defaults_get !== 'function') throw new Error('memory_defaults_get is not available')
      return api.memory_defaults_get()
    },
  })

  const legacy = !hasMethod || (!canNative && canEndless) || native.isError

  const fallback = useQuery({
    enabled: enabled && legacy && canEndless,
    queryKey: memoryDefaultsQueryKeys.legacy,
    queryFn: () => api.endless_settings_get(),
  })

  if (legacy) {
    return {
      data: fallback.data ? defaultsFromEndless(fallback.data) : undefined,
      legacy: true,
      isLoading: fallback.isLoading,
      isError: fallback.isError,
      error: fallback.error ?? null,
    }
  }

  return {
    data: native.data,
    legacy: false,
    isLoading: native.isLoading,
    isError: native.isError,
    error: native.error ?? null,
  }
}

export type MemoryDefaultsApi = Partial<Pick<Api, 'memory_defaults_get' | 'memory_defaults_set' | 'endless_settings_get' | 'endless_settings_set'>>

export interface SetMemoryDefaultsOptions {
  api?: MemoryDefaultsApi
  legacy?: boolean
  currentEndless?: EndlessConfig
}

/**
 * Persist per-kind context mode defaults (`memory_defaults_set`).
 * On older engines without `memory_defaults_set`, writes the legacy `default_*` booleans via `endless_settings_set`.
 */
export async function setMemoryDefaults(defaults: MemoryDefaults, opts?: SetMemoryDefaultsOptions): Promise<MemoryDefaults> {
  const conn = useConnection.getState()
  const api = opts?.api ?? conn.api
  if (!api) throw new Error('Memory defaults unavailable before the connection opened')

  const discovery = conn.discovery
  const useNative =
    opts?.legacy !== undefined
      ? !opts.legacy
      : typeof api.memory_defaults_set === 'function' &&
        (discovery.phase === 'legacy' || discovery.phase === 'connecting' || supports(discovery, { methods: ['memory_defaults_set'] }))

  if (useNative && typeof api.memory_defaults_set === 'function') {
    return api.memory_defaults_set(defaults)
  }

  if (defaults.chat === 'log' || defaults.desk === 'log' || defaults.meeting === 'log') {
    throw new Error('Log mode default requires a newer engine')
  }
  if (typeof api.endless_settings_set !== 'function') {
    throw new Error('Engine does not support saving context defaults')
  }
  const base = opts?.currentEndless ?? (typeof api.endless_settings_get === 'function' ? await api.endless_settings_get() : undefined)
  if (!base) {
    throw new Error('Could not read current context settings for legacy fallback')
  }
  const saved = await api.endless_settings_set({
    ...base,
    default_chat: defaults.chat === 'endless',
    default_desk: defaults.desk === 'endless',
    default_meeting: defaults.meeting === 'endless',
  })
  return defaultsFromEndless(saved)
}
