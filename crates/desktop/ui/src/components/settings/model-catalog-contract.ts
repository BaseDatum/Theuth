/**
 * Frozen TypeScript contract for live `models.dev` catalog status and refresh (design 256).
 *
 * Mirrors the Rust RPC DTOs (`ModelCatalogStatus`, `ModelCatalogRefreshResult`,
 * `ProviderCatalogDiff`, `CatalogSource`, `CatalogRefreshOutcome`) and fixes every
 * user-facing literal string so L4 never drifts from the plan or tests.
 *
 * **CONTRACT-OWNED: lanes must NOT edit this file.**
 */

export type CatalogSource = 'bundled' | 'fetched'

export type CatalogRefreshOutcome = 'updated' | 'not_modified'

export interface ProviderCatalogDiff {
  provider: string
  added: string[]
  removed: string[]
}

export interface ModelCatalogStatus {
  source: CatalogSource
  fetched_at_ms: number | null
  last_attempt_at_ms: number | null
  last_error: string | null
  last_error_at_ms: number | null
  etag: string | null
  provider_count: number
  model_count: number
  auto_refresh: boolean
  refresh_interval_hours: number
  refreshing: boolean
  last_changed_at_ms: number | null
  last_diff: ProviderCatalogDiff[]
}

export interface ModelCatalogRefreshResult {
  outcome: CatalogRefreshOutcome
  diff: ProviderCatalogDiff[]
  status: ModelCatalogStatus
}

/** Frozen UI strings (design 256 §5.4). */
export const CATALOG_STRINGS = {
  sectionTitle: 'Model catalog',
  rowLabel: 'models.dev catalog',
  refreshButton: 'Refresh model catalog',
  refreshingButton: 'Refreshing…',
  sourceFetched: 'Live catalog (models.dev)',
  sourceBundled: 'Bundled catalog (offline fallback)',
  neverFetched: 'Never fetched',
  autoRefreshOff: 'Auto-refresh off',
  upToDate: 'Model catalog is up to date',
} as const
