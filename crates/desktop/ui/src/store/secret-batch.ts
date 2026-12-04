// Batched secret-read approval grouping, windowing, TOCTOU sealing, and selective approve/deny engine (Plan §2.4).
// Owner decisions:
// - Batch card renders ONLY when >= 2 secret-read approvals are pending in a bucket; a single one keeps ApprovalCard.
// - Collect window: batch_idle_secs (default 5 s) after last arrival, capped at batch_max_secs (default 30 s) from first.
// - Seal on window close OR first chip interaction so late arrivals spill into a fresh bucket rather than mutating an active card.

import { useCallback, useEffect, useMemo, useState } from 'react'
import { useApprovalUxSettings } from '@/lib/approval-ux-wire'
import { SECRET_UX_DEFAULTS, type SecretUxSettings, useSecretUxSettings } from '@/lib/secret-show-wire'
import { useApprovals } from '@/store/approvals'
import type { AgentInfo } from '@/store/ui-events'
import {
  activeSecretBatches,
  type SecretApprovalBatch,
  syncSecretBatches,
  useSecretBatchStore,
} from './secret-batch-core'

export * from './secret-batch-core'

/**
 * Live secret-read approval batches for the active engine.
 * - When `scopeSession` is provided, `batches` contains only active (>= 2) batches belonging to `scopeSession`
 *   (or containing approvals from `scopeSession` or its `children` subtree).
 * - Ticks every 1 s while any bucket is still collecting so the countdown banner updates and auto-seals at `closesAt`.
 */
export function useSecretApprovalBatches(
  scopeSession?: string,
  children?: Record<string, AgentInfo>,
): {
  batches: SecretApprovalBatch[]
  allBatches: SecretApprovalBatch[]
  batchedIds: ReadonlySet<string>
  now: number
  sealBatch: (batchId: string) => void
  settings: SecretUxSettings
} {
  const approvals = useApprovals((s) => s.pending)
  const arrived = useApprovals((s) => s.arrived)
  const { settings } = useSecretUxSettings()
  const { settings: approvalUx, loaded: approvalUxLoaded } = useApprovalUxSettings()
  const collectWindowMs = approvalUxLoaded ? approvalUx.collect_window_ms : undefined
  const storeState = useSecretBatchStore((s) => s.state)
  const sync = useSecretBatchStore((s) => s.sync)
  const seal = useSecretBatchStore((s) => s.seal)

  const [now, setNow] = useState(() => Date.now())

  const resolveRoot = useCallback(
    (session: string) => {
      if (scopeSession && (session === scopeSession || Boolean(children?.[session]))) return scopeSession
      return session
    },
    [scopeSession, children],
  )

  // Keep `now` from lagging behind newly arrived approvals before the interval ticks.
  const effectiveNow = useMemo(() => {
    let latest = now
    for (const a of approvals) {
      const at = arrived.get(a.id)
      if (at !== undefined && at > latest) latest = at
    }
    return latest
  }, [now, approvals, arrived])

  // Synchronously derive the up-to-date state for this render, then persist it to the store in an effect
  // so sealing & cross-surface consistency (Transcript, ApprovalsSheet, FloatingComposerDock) stay in sync.
  const effectiveSettings = settings ?? SECRET_UX_DEFAULTS
  const derived = useMemo(
    () => syncSecretBatches(storeState, approvals, arrived, effectiveSettings, effectiveNow, resolveRoot, collectWindowMs),
    [storeState, approvals, arrived, effectiveSettings, effectiveNow, resolveRoot, collectWindowMs],
  )

  useEffect(() => {
    sync(approvals, arrived, effectiveSettings, effectiveNow, resolveRoot, collectWindowMs)
  }, [approvals, arrived, effectiveSettings, effectiveNow, resolveRoot, collectWindowMs, sync])

  const hasOpenBucket = useMemo(() => derived.buckets.some((b) => !b.sealed), [derived.buckets])
  const tickMs = collectWindowMs !== undefined && collectWindowMs < 2000 ? 250 : 1000
  useEffect(() => {
    if (!hasOpenBucket) return
    setNow(Date.now())
    const timer = window.setInterval(() => setNow(Date.now()), tickMs)
    return () => window.clearInterval(timer)
  }, [hasOpenBucket, tickMs])

  const allBatches = useMemo(() => activeSecretBatches(derived), [derived])
  const batches = useMemo(() => {
    if (!scopeSession) return allBatches
    return allBatches.filter(
      (b) =>
        b.rootSession === scopeSession ||
        b.approvals.some((a) => a.session === scopeSession || Boolean(children?.[a.session])),
    )
  }, [allBatches, scopeSession, children])

  const batchedIds = useMemo(() => {
    const ids = new Set<string>()
    for (const b of batches) for (const id of b.ids) ids.add(id)
    return ids
  }, [batches])

  const sealBatch = useCallback((batchId: string) => seal(batchId), [seal])

  return { batches, allBatches, batchedIds, now: effectiveNow, sealBatch, settings: effectiveSettings }
}
