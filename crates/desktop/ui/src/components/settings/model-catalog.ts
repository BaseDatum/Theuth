/**
 * Pure formatting helpers for Settings › Models › Providers › Model catalog (design 256).
 *
 * **OWNED BY L4.**
 */

import {
  CATALOG_STRINGS,
  type ModelCatalogRefreshResult,
  type ModelCatalogStatus,
  type ProviderCatalogDiff,
} from '@/components/settings/model-catalog-contract'

const MAX_DIFF_PREVIEW = 4

function formatDiffPreview(ids: readonly string[]): string {
  const shown = ids.slice(0, MAX_DIFF_PREVIEW).join(', ')
  return ids.length > MAX_DIFF_PREVIEW ? `${shown}, +${ids.length - MAX_DIFF_PREVIEW} more` : shown
}

/** Source + provider/model counts line, e.g. `Live catalog (models.dev) · 24 providers, 412 models`. */
export function catalogSourceText(status: ModelCatalogStatus): string {
  const label = status.source === 'fetched' ? CATALOG_STRINGS.sourceFetched : CATALOG_STRINGS.sourceBundled
  const pWord = status.provider_count === 1 ? 'provider' : 'providers'
  const mWord = status.model_count === 1 ? 'model' : 'models'
  return `${label} · ${status.provider_count} ${pWord}, ${status.model_count} ${mWord}`
}

/** Human-readable last-fetched phrase, e.g. `Last fetched 5m ago` or `Never fetched`. */
export function catalogFetchedText(fetchedAtMs: number | null, nowMs = Date.now()): string {
  if (fetchedAtMs === null) return CATALOG_STRINGS.neverFetched
  const diffSec = Math.max(0, Math.floor((nowMs - fetchedAtMs) / 1000))
  if (diffSec < 60) return 'Last fetched just now'
  if (diffSec < 3600) return `Last fetched ${Math.floor(diffSec / 60)}m ago`
  if (diffSec < 86400) return `Last fetched ${Math.floor(diffSec / 3600)}h ago`
  return `Last fetched ${Math.floor(diffSec / 86400)}d ago`
}

/** Auto-refresh cadence phrase: `Auto-refresh every 24h` or `Auto-refresh off`. */
export function catalogAutoRefreshText(
  status: Pick<ModelCatalogStatus, 'auto_refresh' | 'refresh_interval_hours'>,
): string {
  if (!status.auto_refresh || status.refresh_interval_hours <= 0) return CATALOG_STRINGS.autoRefreshOff
  return `Auto-refresh every ${status.refresh_interval_hours}h`
}

/** Error banner text preserving last-good context, e.g. `Last refresh failed: HTTP 403 Forbidden (using last good catalog)`. */
export function catalogErrorText(error: string): string {
  return `Last refresh failed: ${error} (using last good catalog)`
}

/** Concise per-provider diff lines, e.g. `anthropic: +2 (claude-opus-5-6, claude-sonnet-5-6)`. */
export function catalogDiffLines(diff: readonly ProviderCatalogDiff[]): string[] {
  const lines: string[] = []
  for (const d of diff) {
    if (d.added.length === 0 && d.removed.length === 0) continue
    const parts: string[] = []
    if (d.added.length > 0) parts.push(`+${d.added.length} (${formatDiffPreview(d.added)})`)
    if (d.removed.length > 0) parts.push(`−${d.removed.length} (${formatDiffPreview(d.removed)})`)
    lines.push(`${d.provider}: ${parts.join(', ')}`)
  }
  return lines
}

/** Toast message for a manual `refresh_model_catalog()` reply (design 256 §5.4). */
export function catalogToastText(result: ModelCatalogRefreshResult): string {
  const added = result.diff.reduce((n, d) => n + d.added.length, 0)
  const removed = result.diff.reduce((n, d) => n + d.removed.length, 0)
  if (added === 0 && removed === 0) return CATALOG_STRINGS.upToDate
  const providers = result.diff.filter((d) => d.added.length > 0 || d.removed.length > 0).length
  const pWord = providers === 1 ? 'provider' : 'providers'
  return `Model catalog updated (+${added}, −${removed} across ${providers} ${pWord})`
}
