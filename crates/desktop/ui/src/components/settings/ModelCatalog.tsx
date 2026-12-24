/**
 * Settings › Models › Providers › Model catalog section (design 256).
 *
 * Shows live vs bundled source, last-fetched timestamp, auto-refresh cadence,
 * last error (while keeping the last good catalog active), per-provider diff,
 * and the "Refresh model catalog" button.
 *
 * **OWNED BY L4.**
 */

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { RefreshCw } from 'lucide-react'
import { useState } from 'react'
import {
  catalogAutoRefreshText,
  catalogDiffLines,
  catalogErrorText,
  catalogFetchedText,
  catalogSourceText,
  catalogToastText,
} from '@/components/settings/model-catalog'
import {
  CATALOG_STRINGS,
  type ModelCatalogRefreshResult,
  type ModelCatalogStatus,
} from '@/components/settings/model-catalog-contract'
import { errorText, Row, Section, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'

export function ModelCatalog() {
  const canSupport = useQuerySupport(['model_catalog_status', 'refresh_model_catalog'])
  const api = useApi()
  const qc = useQueryClient()
  const [lastResult, setLastResult] = useState<ModelCatalogRefreshResult | null>(null)
  const hasStatusRpc = typeof (api as { model_catalog_status?: unknown }).model_catalog_status === 'function'
  const hasRefreshRpc = typeof (api as { refresh_model_catalog?: unknown }).refresh_model_catalog === 'function'

  const statusQuery = useQuery<ModelCatalogStatus>({
    enabled: canSupport && hasStatusRpc,
    queryKey: queryKeys.modelCatalog,
    queryFn: () => api.model_catalog_status(),
  })

  const refresh = useAction(() => api.refresh_model_catalog(), {
    keys: [queryKeys.providers, queryKeys.models],
    onSuccess: (res) => {
      setLastResult(res)
      qc.setQueryData(queryKeys.modelCatalog, res.status)
      toast.success(catalogToastText(res))
    },
    onError: (err) => {
      setLastResult(null)
      toast.error(errorText(err))
      // Refresh status query so the newly persisted `last_error` displays in place.
      void qc.invalidateQueries({ queryKey: queryKeys.modelCatalog })
    },
  })

  if (!canSupport) return null
  if (!hasStatusRpc && !statusQuery.data) return null

  const status = statusQuery.data
  const busy = refresh.isPending || !!status?.refreshing
  const diffLines = catalogDiffLines(
    lastResult && lastResult.diff.length > 0 ? lastResult.diff : (status?.last_diff ?? []),
  )

  const description = status ? (
    <>
      <div>{catalogSourceText(status)}</div>
      <div>
        {catalogFetchedText(status.fetched_at_ms)} · {catalogAutoRefreshText(status)}
      </div>
      {status.last_error && (
        <p role="alert" className="mt-1 text-xs text-destructive">
          {catalogErrorText(status.last_error)}
        </p>
      )}
      {diffLines.length > 0 && (
        <ul className="mt-1 space-y-0.5 font-mono text-xs text-fg-secondary">
          {diffLines.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      )}
      {lastResult && lastResult.diff.length === 0 && (
        <p role="status" className="mt-1 text-xs text-fg-tertiary">
          {CATALOG_STRINGS.upToDate}
        </p>
      )}
    </>
  ) : statusQuery.error ? (
    `Could not read catalog status: ${statusQuery.error.message}`
  ) : (
    'Loading catalog status…'
  )

  return (
    <Section title={CATALOG_STRINGS.sectionTitle}>
      <Row label={CATALOG_STRINGS.rowLabel} description={description}>
        <Button
          size="sm"
          variant="outline"
          disabled={!hasRefreshRpc || busy}
          onClick={() => refresh.mutate()}
        >
          <RefreshCw className={busy ? 'animate-spin' : undefined} />
          {busy ? CATALOG_STRINGS.refreshingButton : CATALOG_STRINGS.refreshButton}
        </Button>
      </Row>
    </Section>
  )
}
