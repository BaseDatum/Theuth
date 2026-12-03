import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { useApi } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { EpochsSettings } from '@/rpc/bindings/method.agent.output'

export type { EpochsSettings }

/** Engine defaults for `agent.compact_at` and `agent.compaction.*`. */
export const EPOCHS_DEFAULTS: EpochsSettings = {
  compact_at: 0.8,
  tail_tokens: 40_000,
  image_tokens: 30_000,
  target_tokens: 120_000,
}

/** Validated engine ranges for `EpochsSettings` fields. */
export const EPOCHS_RANGES = {
  compact_at_pct: [30, 98],
  tail_tokens: [2_000, 200_000],
  image_tokens: [0, 200_000],
  target_tokens: [20_000, 1_000_000],
} as const

export const epochsQueryKeys = {
  settings: ['epochs-settings'] as const,
}

/** Convert wire `compact_at` (0 or 0.3–0.98) to UI percentage (0 or 30–98). */
export function compactAtToPercent(value: number): number {
  if (value <= 0) return 0
  return Math.round(value * 100)
}

/** Convert UI percentage (0 or 30–98) to wire `compact_at`; returns `null` when out of range. */
export function percentToCompactAt(pct: number): number | null {
  if (!Number.isFinite(pct)) return null
  const rounded = Math.round(pct)
  if (rounded === 0) return 0
  const [min, max] = EPOCHS_RANGES.compact_at_pct
  if (rounded < min || rounded > max) return null
  return rounded / 100
}

/** Validation message for a UI `compact_at` percentage, or `null` when valid. */
export function compactAtPercentError(pct: number): string | null {
  return percentToCompactAt(pct) === null ? 'Compact at must be 0 (off) or 30–98 %.' : null
}

export function epochsSettingsGet(api: Pick<Api, 'epochs_settings_get'>): Promise<EpochsSettings> {
  return api.epochs_settings_get()
}

export function epochsSettingsSet(api: Pick<Api, 'epochs_settings_set'>, settings: EpochsSettings): Promise<EpochsSettings> {
  return api.epochs_settings_set(settings)
}

export function useEpochsSettings(enabled = true) {
  const supported = useQuerySupport(['epochs_settings_get'])
  const api = useApi()
  const available = supported && typeof api.epochs_settings_get === 'function'
  const query = useQuery({
    enabled: enabled && available,
    queryKey: epochsQueryKeys.settings,
    queryFn: () => epochsSettingsGet(api),
  })
  return { ...query, supported: available }
}
