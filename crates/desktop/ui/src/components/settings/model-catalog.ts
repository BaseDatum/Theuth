/**
 * Pure formatting helpers for Settings › Models › Providers › Model catalog (design 255).
 *
 * **OWNED BY L4.**
 */

import type {
  ModelCatalogRefreshResult,
  ModelCatalogStatus,
  ProviderCatalogDiff,
} from '@/components/settings/model-catalog-contract'

/** Source + provider/model counts line, e.g. `Live catalog (models.dev) · 24 providers, 412 models`. */
export function catalogSourceText(_status: ModelCatalogStatus): string {
  throw new Error('L4: implement catalogSourceText')
}

/** Human-readable last-fetched phrase, e.g. `Last fetched 5m ago` or `Never fetched`. */
export function catalogFetchedText(_fetchedAtMs: number | null, _nowMs?: number): string {
  throw new Error('L4: implement catalogFetchedText')
}

/** Auto-refresh cadence phrase: `Auto-refresh every 24h` or `Auto-refresh off`. */
export function catalogAutoRefreshText(_status: Pick<ModelCatalogStatus, 'auto_refresh' | 'refresh_interval_hours'>): string {
  throw new Error('L4: implement catalogAutoRefreshText')
}

/** Error banner text preserving last-good context, e.g. `Last refresh failed: HTTP 403 Forbidden (using last good catalog)`. */
export function catalogErrorText(_error: string): string {
  throw new Error('L4: implement catalogErrorText')
}

/** Concise per-provider diff lines, e.g. `anthropic: +2 (claude-opus-5-6, claude-sonnet-5-6)`. */
export function catalogDiffLines(_diff: readonly ProviderCatalogDiff[]): string[] {
  throw new Error('L4: implement catalogDiffLines')
}

/** Toast message for a manual `refresh_model_catalog()` reply (design 255 §5.4). */
export function catalogToastText(_result: ModelCatalogRefreshResult): string {
  throw new Error('L4: implement catalogToastText')
}
