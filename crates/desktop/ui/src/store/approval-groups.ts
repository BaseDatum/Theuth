// Live same-tool approval groups hook with 250 ms collecting countdown, auto-explanations, and Double group framing.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  APPROVAL_UX_DEFAULTS,
  type ApprovalUxSettings,
  useApprovalUxApi,
  useApprovalUxMethod,
  useApprovalUxSettings,
} from '@/lib/approval-ux-wire'
import { useApprovalExplain } from '@/store/approval-explain'
import { useApprovals } from '@/store/approvals'
import { doubleStore } from '@/store/double'
import type { AgentInfo } from '@/store/ui-events'
import {
  activeApprovalGroups,
  type ApprovalGroup,
  syncApprovalGroups,
  useApprovalGroupStore,
} from './approval-groups-core'

export * from './approval-groups-core'

/**
 * Live same-tool approval groups for the active engine.
 * - When `scopeSession` is provided, `groups` contains only active groups belonging to `scopeSession`
 *   (or containing approvals from `scopeSession` or its `children` subtree).
 * - Ticks every 250 ms while any bucket is still collecting so the 1.5 s countdown & auto-seal are crisp.
 * - Triggers `explain_approvals` when a group hits `min_group_size` (during collection) and re-requests on seal
 *   if member IDs changed.
 * - Calls `double_evaluate_group` when a group seals so the Double framing hooks see every group.
 */
export function useApprovalGroups(
  scopeSession?: string,
  children?: Record<string, AgentInfo>,
): {
  groups: ApprovalGroup[]
  allGroups: ApprovalGroup[]
  groupedIds: ReadonlySet<string>
  now: number
  settings: ApprovalUxSettings
} {
  const approvals = useApprovals((s) => s.pending)
  const arrived = useApprovals((s) => s.arrived)
  const { settings } = useApprovalUxSettings()
  const uxApi = useApprovalUxApi()
  const canExplain = useApprovalUxMethod('explain_approvals')
  const canDoubleGroup = useApprovalUxMethod('double_evaluate_group')
  const storeState = useApprovalGroupStore((s) => s.state)
  const sync = useApprovalGroupStore((s) => s.sync)
  const explainById = useApprovalExplain((s) => s.byId)
  const markExplaining = useApprovalExplain((s) => s.markExplaining)

  const [now, setNow] = useState(() => Date.now())

  const resolveRoot = useCallback(
    (session: string) => {
      if (scopeSession && (session === scopeSession || Boolean(children?.[session]))) return scopeSession
      return session
    },
    [scopeSession, children],
  )

  // Keep `now` from lagging behind newly arrived approvals before the 250 ms timer ticks.
  const effectiveNow = useMemo(() => {
    let latest = now
    for (const a of approvals) {
      const at = arrived.get(a.id)
      if (at !== undefined && at > latest) latest = at
    }
    return latest
  }, [now, approvals, arrived])

  const effectiveSettings = settings ?? APPROVAL_UX_DEFAULTS
  const derived = useMemo(
    () => syncApprovalGroups(storeState, approvals, arrived, effectiveSettings, effectiveNow, resolveRoot),
    [storeState, approvals, arrived, effectiveSettings, effectiveNow, resolveRoot],
  )

  useEffect(() => {
    sync(approvals, arrived, effectiveSettings, effectiveNow, resolveRoot)
  }, [approvals, arrived, effectiveSettings, effectiveNow, resolveRoot, sync])

  const hasOpenBucket = useMemo(() => derived.groups.some((g) => !g.sealed), [derived.groups])
  useEffect(() => {
    if (!hasOpenBucket) return
    setNow(Date.now())
    const timer = window.setInterval(() => setNow(Date.now()), 250)
    return () => window.clearInterval(timer)
  }, [hasOpenBucket])

  const allGroups = useMemo(
    () => activeApprovalGroups(derived, effectiveSettings.min_group_size),
    [derived, effectiveSettings.min_group_size],
  )
  const groups = useMemo(() => {
    if (!scopeSession) return allGroups
    return allGroups.filter(
      (g) =>
        g.rootSession === scopeSession ||
        g.members.some((m) => m.approval.session === scopeSession || Boolean(children?.[m.approval.session])),
    )
  }, [allGroups, scopeSession, children])

  const groupedIds = useMemo(() => {
    const ids = new Set<string>()
    for (const g of groups) {
      for (const m of g.members) {
        if (m.outcome === 'pending') ids.add(m.approval.id)
      }
    }
    return ids
  }, [groups])

  // Track which group explanations & double evaluations have already been requested so we never double-fire.
  const requestedExplainRef = useRef<Map<string, string>>(new Map())
  const requestedDoubleRef = useRef<Map<string, string>>(new Map())

  useEffect(() => {
    if (!uxApi) return

    const activeIds = new Set(groups.map((g) => g.id))
    for (const k of requestedExplainRef.current.keys()) {
      if (!activeIds.has(k)) requestedExplainRef.current.delete(k)
    }
    for (const k of requestedDoubleRef.current.keys()) {
      if (!activeIds.has(k)) requestedDoubleRef.current.delete(k)
    }

    for (const g of groups) {
      const pendingIds = g.members.filter((m) => m.outcome === 'pending').map((m) => m.approval.id)
      if (pendingIds.length === 0) continue

      // 1. Trigger group explanation on reaching min_group_size, and re-request when sealed if members grew.
      if (canExplain && effectiveSettings.explain_mode !== 'off') {
        const prevKey = requestedExplainRef.current.get(g.id)
        const idsKey = pendingIds.join(',')
        const shouldRequest =
          prevKey === undefined || (g.sealed && prevKey !== `sealed:${idsKey}` && prevKey !== idsKey)

        if (shouldRequest) {
          requestedExplainRef.current.set(g.id, g.sealed ? `sealed:${idsKey}` : idsKey)
          if (effectiveSettings.explain_mode === 'group') {
            markExplaining(g.id, g.rootSession, g.id)
            void uxApi
              .explainApprovals({
                approval_ids: pendingIds,
                group_id: g.id,
                mode: 'group',
                force: false,
              })
              .catch(() => {})
          } else if (g.sealed && effectiveSettings.explain_mode === 'each') {
            for (const id of pendingIds) {
              if (!explainById[id]) markExplaining(id, g.rootSession)
            }
            void uxApi
              .explainApprovals({
                approval_ids: pendingIds,
                mode: 'each',
                force: false,
              })
              .catch(() => {})
          }
        }
      }

      // 2. Notify the double when a group is sealed (and whenever outliers arrive).
      if (g.sealed && canDoubleGroup) {
        const groupExplain = explainById[g.id]
        const flaggedIds = (groupExplain?.outliers ?? [])
          .map((o) => o.approval_id)
          .filter((id) => pendingIds.includes(id))
        const doubleKey = `${pendingIds.join(',')}|${flaggedIds.join(',')}`
        if (requestedDoubleRef.current.get(g.id) !== doubleKey) {
          requestedDoubleRef.current.set(g.id, doubleKey)
          void uxApi
            .doubleEvaluateGroup({
              group_id: g.id,
              session: g.rootSession,
              tool: g.tool,
              risk: g.risk,
              member_ids: pendingIds,
              flagged_ids: flaggedIds,
            })
            .then((pred) => {
              if (pred) doubleStore.getState().predict(pred)
            })
            .catch(() => {})
        }
      }
    }
  }, [groups, uxApi, canExplain, canDoubleGroup, effectiveSettings.explain_mode, explainById, markExplaining])

  return { groups, allGroups, groupedIds, now: effectiveNow, settings: effectiveSettings }
}
