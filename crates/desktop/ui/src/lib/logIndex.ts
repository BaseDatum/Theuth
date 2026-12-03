import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { useApi } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { LogConfig, LogIndexState, LogIndexStatus } from '@/rpc/bindings/method.agent.output'

export type { LogConfig, LogIndexState, LogIndexStatus }

/** Design 232 §8: engine defaults for `agent.log`. */
export const LOG_DEFAULTS: LogConfig = {
  index: true,
  trigram: true,
  index_cap_chars: 65_536,
  marker_turns: 8,
  marker_bytes: 300,
  view_bytes: 16_000,
  prefetch_bytes: 2_000,
  query_ms: 2_000,
  query_rows: 200,
  query_bytes: 16_000,
}

/** Design 232 §8: validated min/max ranges for numeric `agent.log` keys. */
export const LOG_RANGES = {
  index_cap_chars: [4_096, 1_048_576],
  marker_turns: [1, 64],
  marker_bytes: [120, 1_000],
  view_bytes: [4_000, 64_000],
  prefetch_bytes: [0, 8_000],
  query_ms: [200, 10_000],
  query_rows: [10, 2_000],
  query_bytes: [2_000, 64_000],
} as const

export const logQueryKeys = {
  settings: ['log-settings'] as const,
  status: ['log-index-status'] as const,
}

export function logSettingsGet(api: Pick<Api, 'log_settings_get'>): Promise<LogConfig> {
  return api.log_settings_get()
}

export function logSettingsSet(api: Pick<Api, 'log_settings_set'>, config: LogConfig): Promise<LogConfig> {
  return api.log_settings_set(config)
}

export function logIndexStatus(api: Pick<Api, 'log_index_status'>): Promise<LogIndexStatus> {
  return api.log_index_status()
}

export function logIndexRebuild(api: Pick<Api, 'log_index_rebuild'>): Promise<LogIndexStatus> {
  return api.log_index_rebuild()
}

export function logIndexDelete(api: Pick<Api, 'log_index_delete'>): Promise<LogIndexStatus> {
  return api.log_index_delete()
}

export function useLogSettings(enabled = true) {
  const supported = useQuerySupport(['log_settings_get'])
  const api = useApi()
  const available = supported && typeof api.log_settings_get === 'function'
  return useQuery({
    enabled: enabled && available,
    queryKey: logQueryKeys.settings,
    queryFn: () => logSettingsGet(api),
  })
}

export function useLogIndexStatus(enabled = true) {
  const supported = useQuerySupport(['log_index_status'])
  const api = useApi()
  const available = supported && typeof api.log_index_status === 'function'
  return useQuery({
    enabled: enabled && available,
    queryKey: logQueryKeys.status,
    queryFn: () => logIndexStatus(api),
    refetchInterval: (q) => {
      const st = q.state.data?.state
      return st === 'building' || st === 'rebuilding' ? 2_000 : false
    },
  })
}

/** Human-readable index readiness label for Settings and the Context panel. */
export function logIndexStateLabel(status: Pick<LogIndexStatus, 'state' | 'percent'>): string {
  switch (status.state) {
    case 'off':
      return 'Off'
    case 'building':
      return `Building (${status.percent} %)`
    case 'rebuilding':
      return `Rebuilding (${status.percent} %)`
    case 'ready':
      return 'Ready'
    case 'error':
      return 'Error'
  }
}

/** Remove any `<log_hits>…</log_hits>` prefetch block from rendered view text. */
export function stripLogHits(text: string): string {
  return text.replace(/<log_hits>[\s\S]*?<\/log_hits>/g, '').trim()
}
