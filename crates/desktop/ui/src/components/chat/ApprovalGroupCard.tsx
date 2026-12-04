// Grouped same-tool approval card (Design 239, visual spec: docs/mocks/239-approval-group-mock.html states A-E).
// Renders pending approvals of one tool & one risk tier (read_only or mutating only; destructive & always_ask never group).
// States:
// - A: Collecting — countdown banner, group explanation loading, ALL action buttons disabled until window seals.
// - B: Collapsed (default when > collapse_after) — group summary + flagged outliers pinned outside fold + first 3 others + pattern chips.
// - C: Expanded — per-row checkboxes, select helpers (all / none / pattern / by agent), per-row Explain, footer Allow K / Deny other M.
// - D: Partly decided — remaining count header, 3-segment progress bar (allowed / denied / waiting), collapsible "show N decided".
// - Double framing — DoubleCard + DoubleChip (showNone) + preselect on group action buttons.

import { AlertCircle, AlertTriangle, Check, ChevronDown, ChevronRight, Minus, Sparkles } from 'lucide-react'
import { memo, useMemo, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  type ApprovalExplained,
  type ApprovalOutlier,
  type ApprovalUxApi,
  useApprovalUxApi,
  useApprovalUxMethod,
} from '@/lib/approval-ux-wire'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import { disclosureKey, useDisclosure } from '@/lib/tool-runs'
import {
  isSecretShowUnsupported,
  type SecretShowApi,
  useSecretShowApi,
} from '@/lib/secret-show-wire'
import { cn } from '@/lib/utils'
import { useApprovalExplain } from '@/store/approval-explain'
import {
  type ApprovalGroup,
  type ApprovalGroupMember,
  buildGroupDecisions,
  type GroupDecisionMode,
  groupCounts,
  groupWindowSecsLabel,
  memberIdsByAgent,
  memberIdsByPattern,
  patternCounts,
} from '@/store/approval-groups-core'
import { useApprovals } from '@/store/approvals'
import type { AgentInfo } from '@/store/ui-events'
import { shortCallSummary } from './BatchApprovalCard'
import { DoubleCard, DoubleChip, preselect, useDoubleCard } from './DoubleChip'

const RISK_LABEL: Record<'read_only' | 'mutating', string> = {
  read_only: 'read-only',
  mutating: 'mutating',
}

const COLLAPSED_PREVIEW_COUNT = 3

function agentLabel(sessionId: string, rootSession: string, agents?: Record<string, AgentInfo>): string {
  if (sessionId === rootSession) return 'main'
  const child = agents?.[sessionId]
  if (child?.name) return child.name
  return sessionId.slice(0, 8)
}

function cleanCaution(caution: string): string {
  return caution.replace(/:+\s*$/, '').trim()
}

export interface ApprovalGroupCardProps {
  group: ApprovalGroup
  now: number
  agents?: Record<string, AgentInfo>
  collapseAfter?: number
  /** Optional RPC overrides (used by tests); defaults to connected APIs. */
  secretApi?: SecretShowApi | null
  uxApi?: ApprovalUxApi | null
}

export const ApprovalGroupCard = memo(function ApprovalGroupCard({
  group,
  now,
  agents,
  collapseAfter = 5,
  secretApi: secretApiOverride,
  uxApi: uxApiOverride,
}: ApprovalGroupCardProps) {
  const api = useApi()
  const connectedSecretApi = useSecretShowApi()
  const secretApi = secretApiOverride !== undefined ? secretApiOverride : connectedSecretApi
  const connectedUxApi = useApprovalUxApi()
  const uxApi = uxApiOverride !== undefined ? uxApiOverride : connectedUxApi
  const canExplainMethod = useApprovalUxMethod('explain_approvals')
  const canExplain = uxApiOverride !== undefined ? uxApiOverride !== null : canExplainMethod && uxApi !== null

  const explainById = useApprovalExplain((s) => s.byId)
  const markExplaining = useApprovalExplain((s) => s.markExplaining)

  const [expanded, setExpanded] = useDisclosure(disclosureKey('approval-group', group.id, 'expanded'))
  const [showDecided, setShowDecided] = useDisclosure(disclosureKey('approval-group', group.id, 'decided'))
  const [agentMenuOpen, setAgentMenuOpen] = useDisclosure(disclosureKey('approval-group', group.id, 'agent-menu'))
  const [deselected, setDeselected] = useState<ReadonlySet<string>>(() => new Set())
  const [busy, setBusy] = useState(false)

  const counts = useMemo(() => groupCounts(group), [group])
  const pendingMembers = useMemo(() => group.members.filter((m) => m.outcome === 'pending'), [group.members])
  const decidedMembers = useMemo(() => group.members.filter((m) => m.outcome !== 'pending'), [group.members])
  const isPartlyDecided = counts.decided > 0 && counts.pending > 0

  const collecting = !group.sealed
  const secsLabel = groupWindowSecsLabel(group, now)
  const buttonsLocked = collecting || busy

  const groupExplain: ApprovalExplained | undefined = explainById[group.id]
  const outlierById = useMemo(() => {
    const map = new Map<string, ApprovalOutlier>()
    for (const o of groupExplain?.outliers ?? []) {
      map.set(o.approval_id, o)
    }
    return map
  }, [groupExplain])

  const flaggedIds = useMemo(() => new Set(outlierById.keys()), [outlierById])
  const flaggedPending = useMemo(
    () => pendingMembers.filter((m) => flaggedIds.has(m.approval.id)),
    [pendingMembers, flaggedIds],
  )
  const routinePending = useMemo(
    () => pendingMembers.filter((m) => !flaggedIds.has(m.approval.id)),
    [pendingMembers, flaggedIds],
  )

  const selectedPendingIds = useMemo(() => {
    const out = new Set<string>()
    for (const m of pendingMembers) {
      if (!deselected.has(m.approval.id)) out.add(m.approval.id)
    }
    return out
  }, [pendingMembers, deselected])

  const selectedCount = selectedPendingIds.size
  const unselectedCount = counts.pending - selectedCount

  // Agent summary for header & "by agent" select helper.
  const { agentCount, scopeSubtitle, distinctAgents } = useMemo(() => {
    const bySession = new Map<string, { id: string; label: string; count: number }>()
    for (const m of group.members) {
      const sid = m.approval.session
      const existing = bySession.get(sid)
      if (existing) existing.count++
      else bySession.set(sid, { id: sid, label: agentLabel(sid, group.rootSession, agents), count: 1 })
    }
    const list = [...bySession.values()]
    const hasMain = bySession.has(group.rootSession)
    const subCount = list.length - (hasMain ? 1 : 0)
    let scope = 'main'
    if (hasMain && subCount > 0) {
      scope = subCount <= 2 ? list.map((a) => a.label).join(' + ') : `main + ${subCount} subagents`
    } else if (subCount > 0) {
      scope = subCount <= 2 ? list.map((a) => a.label).join(' + ') : `${subCount} subagents`
    }
    return {
      agentCount: Math.max(1, list.length),
      scopeSubtitle: `${scope} · ${RISK_LABEL[group.risk]}`,
      distinctAgents: list,
    }
  }, [group.members, group.rootSession, group.risk, agents])

  // Double framing hooks (Contract §5.2): preselect on group action buttons when rung >= 1.
  const double = useDoubleCard([group.id])
  const pick = preselect(double.prediction, ['Allow all', 'Allow routine', 'Deny all'])

  // Collapse logic: collapse groups larger than `collapseAfter`, keeping all flagged rows + first 3 routine rows visible.
  const canFold = !expanded && routinePending.length > COLLAPSED_PREVIEW_COUNT && group.members.length > collapseAfter
  const visibleRoutine = canFold ? routinePending.slice(0, COLLAPSED_PREVIEW_COUNT) : routinePending
  const hiddenRoutine = canFold ? routinePending.slice(COLLAPSED_PREVIEW_COUNT) : []
  const hiddenPatterns = useMemo(() => patternCounts(hiddenRoutine), [hiddenRoutine])
  const allPendingPatterns = useMemo(() => patternCounts(pendingMembers), [pendingMembers])

  // Count how many pending rows still have no individual explanation (for "Explain each (n left)").
  const unexplainedPendingIds = useMemo(
    () =>
      pendingMembers
        .filter((m) => {
          const ex = explainById[m.approval.id]
          return !ex || ex.state === 'failed' || ex.state === 'cancelled'
        })
        .map((m) => m.approval.id),
    [pendingMembers, explainById],
  )

  const toggleRow = (id: string) => {
    if (buttonsLocked) return
    setDeselected((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const selectAll = () => {
    if (buttonsLocked) return
    setDeselected(new Set())
  }

  const selectNone = () => {
    if (buttonsLocked) return
    setDeselected(new Set(pendingMembers.map((m) => m.approval.id)))
  }

  const selectOnlyIds = (ids: readonly string[]) => {
    if (buttonsLocked) return
    const keep = new Set(ids)
    setDeselected(new Set(pendingMembers.filter((m) => !keep.has(m.approval.id)).map((m) => m.approval.id)))
  }

  const submitDecisions = async (
    decisions: ReturnType<typeof buildGroupDecisions>,
    label?: string,
  ) => {
    if (buttonsLocked || decisions.length === 0) return
    setBusy(true)
    try {
      if (secretApi) {
        try {
          const result = await secretApi.resolveApprovalBatch(decisions, null)
          for (const id of result.already_resolved) useApprovals.getState().resolve(id)
          if (label) toast.success(label)
          return
        } catch (e) {
          if (!isSecretShowUnsupported(e)) throw e
        }
      }
      for (const d of decisions) {
        const ok = await api.resolve_approval(d.id, d.decision)
        if (!ok) useApprovals.getState().resolve(d.id)
      }
      if (label) toast.success(label)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  const submitMode = (mode: GroupDecisionMode) => {
    const decisions = buildGroupDecisions(group.members, {
      mode,
      selectedIds: selectedPendingIds,
      flaggedIds,
    })
    void submitDecisions(decisions)
  }

  const resolveSingle = (id: string, decision: 'allow' | 'deny') => {
    void submitDecisions([{ id, decision, reason: null }])
  }

  const requestGroupExplain = () => {
    if (!uxApi) return
    const ids = pendingMembers.map((m) => m.approval.id)
    if (ids.length === 0) return
    markExplaining(group.id, group.rootSession, group.id)
    void uxApi
      .explainApprovals({
        approval_ids: ids,
        group_id: group.id,
        mode: 'group',
        force: true,
      })
      .catch((e) => toast.error(e instanceof Error ? e.message : String(e)))
  }

  const requestRowExplain = (id: string) => {
    if (!uxApi) return
    markExplaining(id, group.rootSession)
    void uxApi
      .explainApprovals({
        approval_ids: [id],
        mode: 'each',
        force: true,
      })
      .catch((e) => toast.error(e instanceof Error ? e.message : String(e)))
  }

  const requestExplainEach = () => {
    if (!uxApi || unexplainedPendingIds.length === 0) return
    for (const id of unexplainedPendingIds) {
      markExplaining(id, group.rootSession)
    }
    void uxApi
      .explainApprovals({
        approval_ids: unexplainedPendingIds,
        mode: 'each',
        force: true,
      })
      .catch((e) => toast.error(e instanceof Error ? e.message : String(e)))
  }

  const renderGroupExplanation = () => {
    if (!groupExplain || groupExplain.state === 'obvious' || groupExplain.state === 'cancelled') return null
    if (groupExplain.state === 'explaining') {
      return (
        <div
          data-group-explain="explaining"
          className="mt-2 flex items-start gap-2 text-[13px] leading-[1.45]"
        >
          <Sparkles className="mt-0.5 size-3.5 shrink-0 text-fg-secondary opacity-70" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <span className="text-xs text-fg-secondary">Explaining the group…</span>
            <div className="mt-1.5 h-2.5 w-4/5 animate-pulse rounded-full bg-fg-primary/10" aria-hidden="true" />
          </div>
        </div>
      )
    }
    if (groupExplain.state === 'failed') {
      return (
        <div
          data-group-explain="failed"
          className="mt-2 flex items-start gap-2 text-xs leading-[1.45] text-fg-secondary"
        >
          <AlertCircle className="mt-0.5 size-3.5 shrink-0 opacity-70" aria-hidden="true" />
          <div>
            No explanation — {groupExplain.error || 'model timed out'}.{' '}
            {canExplain && (
              <button
                type="button"
                data-group-explain-retry=""
                onClick={requestGroupExplain}
                className="cursor-pointer underline underline-offset-2 hover:text-foreground"
              >
                Retry
              </button>
            )}
          </div>
        </div>
      )
    }
    if (groupExplain.state === 'ready' && groupExplain.text) {
      const caution = groupExplain.caution ? cleanCaution(groupExplain.caution) : null
      return (
        <div
          data-group-explain={caution ? 'caution' : 'ready'}
          className={cn(
            'mt-2 flex items-start gap-2 text-[13px] leading-[1.45]',
            caution && 'text-danger',
          )}
        >
          {caution ? (
            <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
          ) : (
            <Sparkles className="mt-0.5 size-3.5 shrink-0 text-fg-secondary opacity-70" aria-hidden="true" />
          )}
          <div className="min-w-0 flex-1">
            {caution && <strong className="font-semibold">{caution}: </strong>}
            <span>{groupExplain.text}</span>
            {flaggedPending.length > 0 && (
              <span className="ml-1 text-danger">
                {flaggedPending.length} {flaggedPending.length === 1 ? 'does' : 'do'} something else, shown below.
              </span>
            )}
            <span className="ml-1.5 whitespace-nowrap text-[11px] text-fg-secondary">
              {groupExplain.source || 'title model · 1 call'}
            </span>
          </div>
        </div>
      )
    }
    return null
  }

  const renderMemberRow = (member: ApprovalGroupMember, isFlagged: boolean) => {
    const id = member.approval.id
    const isPending = member.outcome === 'pending'
    const checked = isPending && selectedPendingIds.has(id)
    const cmd = shortCallSummary(member.approval.tool, member.approval.args) || member.approval.tool
    const outlier = outlierById.get(id)
    const rowExplain = explainById[id]
    const who = distinctAgents.length > 1 ? agentLabel(member.approval.session, group.rootSession, agents) : null

    const showRowExplaining = rowExplain?.state === 'explaining'
    const showRowReady = rowExplain?.state === 'ready' && Boolean(rowExplain.text)
    const showRowFailed = rowExplain?.state === 'failed'
    const showOutlierExplain = !showRowExplaining && !showRowReady && Boolean(outlier?.text)

    return (
      <div
        key={id}
        data-group-row={id}
        data-group-row-flagged={isFlagged ? 'true' : undefined}
        data-group-row-outcome={member.outcome}
        className={cn(
          'grid grid-cols-[18px_1fr_auto] items-center gap-2 border-b border-border-subtle py-1.5 text-xs',
          isFlagged && 'bg-danger/10 -mx-2 rounded-md px-2',
          !isPending && 'opacity-70',
        )}
      >
        {isPending ? (
          <button
            type="button"
            role="checkbox"
            aria-checked={checked}
            aria-label={`Select ${cmd}`}
            data-row-checkbox={id}
            disabled={buttonsLocked}
            onClick={() => toggleRow(id)}
            className={cn(
              'grid size-3.5 shrink-0 cursor-pointer place-items-center rounded border text-[10px] transition-colors disabled:cursor-not-allowed disabled:opacity-50',
              checked
                ? 'border-foreground bg-foreground text-background'
                : 'border-border-strong bg-transparent text-transparent',
            )}
          >
            <Check className="size-2.5 stroke-[3]" aria-hidden="true" />
          </button>
        ) : (
          <span className="size-3.5 shrink-0" aria-hidden="true" />
        )}

        <span
          className={cn(
            'min-w-0 truncate font-mono text-xs',
            isFlagged ? 'text-foreground' : 'text-fg-secondary',
          )}
          title={cmd}
        >
          {who && <span className="mr-1.5 font-sans text-[11px] font-medium text-fg-tertiary">{who} ·</span>}
          {cmd}
        </span>

        <div className="flex shrink-0 items-center gap-1">
          {!isPending ? (
            <span
              className={cn(
                'whitespace-nowrap text-[11px] font-medium',
                member.outcome === 'allowed' ? 'text-success' : 'text-danger',
              )}
            >
              {member.outcome === 'timed_out' ? 'timed out' : member.outcome}
            </span>
          ) : (
            <>
              {isFlagged && (
                <>
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    data-row-allow={id}
                    disabled={buttonsLocked}
                    onClick={() => resolveSingle(id, 'allow')}
                    className="h-6 px-2 text-[11.5px]"
                  >
                    Allow
                  </Button>
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    data-row-deny={id}
                    disabled={buttonsLocked}
                    onClick={() => resolveSingle(id, 'deny')}
                    className="h-6 px-2 text-[11.5px]"
                  >
                    Deny
                  </Button>
                </>
              )}
              {!isFlagged && showRowExplaining && (
                <span className="text-[11px] text-fg-secondary">Explaining…</span>
              )}
              {!isFlagged && showRowReady && (
                <span className="text-[11px] text-fg-secondary">explained</span>
              )}
              {!isFlagged && !showRowExplaining && !showRowReady && canExplain && (
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  data-row-explain={id}
                  disabled={busy}
                  onClick={() => requestRowExplain(id)}
                  className="h-6 px-2 text-[11.5px] text-fg-secondary"
                >
                  Explain
                </Button>
              )}
            </>
          )}
        </div>

        {showRowExplaining && (
          <div data-row-explain-state="explaining" className="col-span-2 col-start-2 py-0.5">
            <div className="h-2.5 w-3/5 animate-pulse rounded-full bg-fg-primary/10" aria-hidden="true" />
          </div>
        )}

        {showRowReady && rowExplain?.text && (
          <div
            data-row-explain-state={rowExplain.caution ? 'caution' : 'ready'}
            className={cn(
              'col-span-2 col-start-2 py-0.5 text-[12.5px] leading-snug',
              rowExplain.caution ? 'text-danger' : 'text-foreground',
            )}
          >
            {rowExplain.caution && (
              <strong className="font-semibold">{cleanCaution(rowExplain.caution)}: </strong>
            )}
            {rowExplain.text}
            <span className="ml-1.5 whitespace-nowrap text-[11px] text-fg-secondary">
              {rowExplain.source || 'title model'}
            </span>
          </div>
        )}

        {showRowFailed && (
          <div
            data-row-explain-state="failed"
            className="col-span-2 col-start-2 py-0.5 text-xs text-fg-secondary"
          >
            No explanation — {rowExplain.error || 'model timed out'}.{' '}
            {canExplain && (
              <button
                type="button"
                onClick={() => requestRowExplain(id)}
                className="cursor-pointer underline underline-offset-2 hover:text-foreground"
              >
                Retry
              </button>
            )}
          </div>
        )}

        {showOutlierExplain && outlier && (
          <div
            data-row-outlier-explain={id}
            className="col-span-2 col-start-2 py-0.5 text-[12.5px] leading-snug text-danger"
          >
            {outlier.caution && <strong className="font-semibold">{cleanCaution(outlier.caution)}: </strong>}
            {outlier.text}
            <span className="ml-1.5 whitespace-nowrap text-[11px] text-fg-secondary">from group</span>
          </div>
        )}
      </div>
    )
  }

  const allSelected = selectedCount === counts.pending && counts.pending > 0
  const partSelected = selectedCount > 0 && selectedCount < counts.pending
  const showSelectionFooter = expanded || partSelected || selectedCount === 0

  return (
    <DoubleCard
      ids={[group.id]}
      anchor={group.id}
      className="my-2 min-w-0 rounded-xl border border-warning-border bg-warning-bg px-4 py-3 text-sm"
    >
      <section data-approval-group-card={group.id} aria-label={`Allow ${counts.total} ${group.tool} calls?`}>
        {/* State A: Collecting banner */}
        {collecting && (
          <div
            data-group-collecting=""
            className="mb-2.5 flex items-center gap-2 rounded-lg bg-fg-primary/5 px-2.5 py-1.5 text-xs text-fg-secondary"
          >
            <span className="size-2 shrink-0 animate-pulse rounded-full bg-amber-500" aria-hidden="true" />
            <span>
              Collecting — {counts.total} {group.tool} calls from {agentCount}{' '}
              {agentCount === 1 ? 'agent' : 'agents'} … window closes in{' '}
              <strong className="font-semibold text-foreground tabular-nums">{secsLabel}</strong> s
            </span>
          </div>
        )}

        {/* Header */}
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-semibold text-foreground">
            {isPartlyDecided
              ? `${counts.pending} of ${counts.total} ${group.tool} calls still waiting`
              : `Allow ${counts.total} ${group.tool} calls?`}
          </span>
          {!isPartlyDecided && (
            <span className="text-xs text-fg-secondary">
              {expanded ? `${selectedCount} selected` : scopeSubtitle}
            </span>
          )}
          {flaggedPending.length > 0 && (
            <Badge
              variant="outline"
              data-group-flagged-chip=""
              className="border-danger/40 px-2 py-0 text-[11px] font-normal text-danger"
            >
              {flaggedPending.length} flagged
            </Badge>
          )}
          <DoubleChip ids={[group.id]} showNone className="ml-auto" />
        </div>

        {/* State D: Partial-decision progress bar */}
        {isPartlyDecided && (
          <div data-group-progress="" className="mt-2.5">
            <div className="flex h-1.5 overflow-hidden rounded-full bg-fg-primary/10">
              {counts.allowed > 0 && (
                <div
                  data-progress-allowed=""
                  className="bg-success transition-all"
                  style={{ width: `${(counts.allowed / counts.total) * 100}%` }}
                />
              )}
              {counts.denied > 0 && (
                <div
                  data-progress-denied=""
                  className="bg-danger transition-all"
                  style={{ width: `${(counts.denied / counts.total) * 100}%` }}
                />
              )}
              {counts.pending > 0 && (
                <div
                  data-progress-waiting=""
                  className="bg-amber-500 transition-all"
                  style={{ width: `${(counts.pending / counts.total) * 100}%` }}
                />
              )}
            </div>
            <div className="mt-1 text-xs text-fg-secondary tabular-nums">
              {counts.allowed} allowed · {counts.denied} denied · {counts.pending} waiting
            </div>
          </div>
        )}

        {/* Group explanation (States A, B, and C when available) */}
        {!isPartlyDecided && renderGroupExplanation()}

        {/* Rows (hidden while State A collecting, shown once sealed) */}
        {!collecting && (
          <div className="mt-2.5 border-t border-border-subtle">
            {/* State C: Select-helper bar */}
            {expanded && (
              <div
                data-group-select-bar=""
                className="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-border-subtle py-1.5 text-[11.5px] text-fg-secondary"
              >
                <button
                  type="button"
                  role="checkbox"
                  aria-checked={allSelected ? true : partSelected ? 'mixed' : false}
                  aria-label="Toggle all calls"
                  disabled={buttonsLocked}
                  onClick={() => (allSelected ? selectNone() : selectAll())}
                  className={cn(
                    'grid size-3.5 shrink-0 cursor-pointer place-items-center rounded border text-[10px]',
                    allSelected || partSelected
                      ? 'border-foreground bg-foreground text-background'
                      : 'border-border-strong bg-transparent text-transparent',
                  )}
                >
                  {partSelected ? (
                    <Minus className="size-2.5 stroke-[3]" aria-hidden="true" />
                  ) : (
                    <Check className="size-2.5 stroke-[3]" aria-hidden="true" />
                  )}
                </button>
                <span>Select:</span>
                <button
                  type="button"
                  data-select-all=""
                  onClick={selectAll}
                  className="cursor-pointer underline-offset-2 hover:text-foreground hover:underline"
                >
                  all
                </button>
                <span aria-hidden="true">·</span>
                <button
                  type="button"
                  data-select-none=""
                  onClick={selectNone}
                  className="cursor-pointer underline-offset-2 hover:text-foreground hover:underline"
                >
                  none
                </button>
                {allPendingPatterns.map((p) => (
                  <span key={p.pattern} className="inline-flex items-center gap-1.5">
                    <span aria-hidden="true">·</span>
                    <button
                      type="button"
                      data-select-pattern={p.pattern}
                      onClick={() => selectOnlyIds(memberIdsByPattern(group.members, p.pattern))}
                      className="cursor-pointer underline underline-offset-2 hover:text-foreground"
                    >
                      {p.pattern} ×{p.count}
                    </button>
                  </span>
                ))}
                {distinctAgents.length > 0 && (
                  <span className="relative inline-flex items-center gap-1.5">
                    <span aria-hidden="true">·</span>
                    <button
                      type="button"
                      data-select-by-agent-toggle=""
                      onClick={() => setAgentMenuOpen((o) => !o)}
                      className="inline-flex cursor-pointer items-center gap-0.5 hover:text-foreground"
                    >
                      by agent <ChevronDown className="size-3" aria-hidden="true" />
                    </button>
                    {agentMenuOpen && (
                      <span
                        data-select-agent-menu=""
                        className="inline-flex flex-wrap items-center gap-1 pl-1"
                      >
                        {distinctAgents.map((a) => (
                          <button
                            key={a.id}
                            type="button"
                            data-select-agent={a.id}
                            onClick={() => {
                              selectOnlyIds(memberIdsByAgent(group.members, a.id))
                              setAgentMenuOpen(false)
                            }}
                            className="cursor-pointer rounded-full border border-border-subtle px-2 py-0 text-[11px] hover:bg-layer-2 hover:text-foreground"
                          >
                            {a.label} ×{a.count}
                          </button>
                        ))}
                      </span>
                    )}
                  </span>
                )}
              </div>
            )}

            {/* Flagged pending rows (pinned outside fold) */}
            {flaggedPending.map((m) => renderMemberRow(m, true))}

            {/* Routine pending rows (first 3 when collapsed, all when expanded) */}
            {visibleRoutine.map((m) => renderMemberRow(m, false))}
          </div>
        )}

        {/* Fold / Collapse bar */}
        {!collecting && canFold && hiddenRoutine.length > 0 && (
          <button
            type="button"
            data-group-expand=""
            onClick={() => setExpanded(true)}
            className="mt-1.5 flex w-full cursor-pointer flex-wrap items-center gap-1.5 pt-1 text-left text-xs text-fg-secondary hover:text-foreground"
          >
            <ChevronRight className="size-3.5 shrink-0" aria-hidden="true" />
            <span>{hiddenRoutine.length} more like these</span>
            {hiddenPatterns.map((p) => (
              <span
                key={p.pattern}
                data-pattern-chip={p.pattern}
                className="rounded-full border border-border-subtle px-2 py-0 text-[11px] tabular-nums"
              >
                {p.pattern} ×{p.count}
              </span>
            ))}
          </button>
        )}

        {!collecting && expanded && group.members.length > collapseAfter && (
          <button
            type="button"
            data-group-collapse=""
            onClick={() => setExpanded(false)}
            className="mt-1.5 inline-flex cursor-pointer items-center gap-1 pt-1 text-xs text-fg-secondary hover:text-foreground"
          >
            ▴ collapse
          </button>
        )}

        {/* State D: collapsible decided rows */}
        {isPartlyDecided && decidedMembers.length > 0 && (
          <div className="mt-1.5">
            <button
              type="button"
              data-group-toggle-decided=""
              onClick={() => setShowDecided((s) => !s)}
              className="inline-flex cursor-pointer items-center gap-1 pt-1 text-xs text-fg-secondary hover:text-foreground"
            >
              {showDecided ? (
                <ChevronDown className="size-3.5" aria-hidden="true" />
              ) : (
                <ChevronRight className="size-3.5" aria-hidden="true" />
              )}
              <span>
                {showDecided ? 'hide' : 'show'} {decidedMembers.length} decided
              </span>
            </button>
            {showDecided && (
              <div data-group-decided-list="" className="mt-1 border-t border-border-subtle">
                {decidedMembers.map((m) => renderMemberRow(m, flaggedIds.has(m.approval.id)))}
              </div>
            )}
          </div>
        )}

        {/* Action footer */}
        <div className="mt-3 flex flex-wrap items-center gap-2">
          {collecting ? (
            <>
              <Button
                type="button"
                size="sm"
                variant="default"
                disabled
                data-group-allow-all=""
              >
                Allow all
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled
                data-group-deny-all=""
              >
                Deny all
              </Button>
              <span className="ml-auto text-xs text-fg-secondary">
                Buttons unlock when the window closes
              </span>
            </>
          ) : showSelectionFooter ? (
            <>
              <Button
                type="button"
                size="sm"
                variant="default"
                data-group-allow-selected=""
                disabled={buttonsLocked || selectedCount === 0}
                onClick={() => submitMode('allow_selected')}
              >
                Allow {selectedCount} selected
              </Button>
              {unselectedCount > 0 ? (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  data-group-deny-unselected=""
                  disabled={buttonsLocked}
                  onClick={() => submitMode('deny_unselected')}
                >
                  Deny the other {unselectedCount}
                </Button>
              ) : (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  data-group-deny-all=""
                  disabled={buttonsLocked}
                  onClick={() => submitMode('deny_all')}
                >
                  Deny all
                </Button>
              )}
              {canExplain && (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  data-group-explain-each=""
                  disabled={busy || unexplainedPendingIds.length === 0}
                  onClick={requestExplainEach}
                  className="ml-auto text-fg-secondary"
                >
                  Explain each ({unexplainedPendingIds.length} left)
                </Button>
              )}
            </>
          ) : (
            <>
              <Button
                type="button"
                size="sm"
                variant={pick === 1 || pick === 2 ? 'outline' : 'default'}
                data-group-allow-all=""
                disabled={buttonsLocked || counts.pending === 0}
                onClick={() => submitMode('allow_all')}
              >
                Allow {counts.pending}
              </Button>
              {flaggedPending.length > 0 && routinePending.length > 0 && (
                <Button
                  type="button"
                  size="sm"
                  variant={pick === 1 ? 'default' : 'outline'}
                  data-group-allow-routine=""
                  disabled={buttonsLocked}
                  onClick={() => submitMode('allow_routine_deny_flagged')}
                >
                  Allow {routinePending.length}, deny flagged
                </Button>
              )}
              <Button
                type="button"
                size="sm"
                variant={pick === 2 ? 'default' : 'outline'}
                data-group-deny-all=""
                disabled={buttonsLocked || counts.pending === 0}
                onClick={() => submitMode('deny_all')}
              >
                Deny all
              </Button>
              {canExplain && (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  data-group-explain-each=""
                  disabled={busy || unexplainedPendingIds.length === 0}
                  onClick={requestExplainEach}
                  className="ml-auto text-fg-secondary"
                >
                  Explain each
                </Button>
              )}
            </>
          )}
        </div>
      </section>
    </DoubleCard>
  )
})
