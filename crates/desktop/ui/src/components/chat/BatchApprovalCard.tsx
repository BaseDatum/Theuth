// Batched secret-read approval card (Plan §2.4, mock docs/mocks/secret-cards-mock.html §2).
// Groups >= 2 secret-read approvals arriving in a configurable collect window into one card with per-secret chips,
// call breakdown across main session + subagents, selective approve/deny, TOCTOU sealing on window close or first
// chip interaction, and an optional per-session secret-read remember toggle (mutating/destructive tool risk still asks).

import { Check, Lock } from 'lucide-react'
import { memo, useEffect, useMemo, useState } from 'react'
import { Button } from '@/components/ui/button'
import { describe } from '@/lib/describe'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import {
  isSecretShowUnsupported,
  type SecretShowApi,
  type SecretSourceKind,
  type SessionSecretAllow,
  useSecretShowApi,
} from '@/lib/secret-show-wire'
import { cn } from '@/lib/utils'
import { useApprovals } from '@/store/approvals'
import {
  batchWindowElapsedSecs,
  batchWindowSecsLeft,
  buildBatchDecisions,
  computeCallStates,
  computeChips,
  type SecretApprovalBatch,
} from '@/store/secret-batch'
import type { AgentInfo } from '@/store/ui-events'

/** Source indicator dot color matching docs/mocks/secret-cards-mock.html. */
export function sourceDotColor(source: SecretSourceKind): string {
  switch (source) {
    case 'vault':
      return '#7c3aed'
    case 'bw':
      return '#175ddc'
    case 'aws':
      return '#c2410c'
    default:
      return '#6b7280'
  }
}

/** One-line summary of a tool call's arguments for the batch call breakdown. */
export function shortCallSummary(tool: string, args: unknown): string {
  if (tool === 'secret_show' && typeof args === 'object' && args !== null) {
    const ref = (args as Record<string, unknown>).ref
    if (typeof ref === 'string' && ref.length > 0) return `show you ${ref}`
  }
  const lines = describe(tool, args)
  const first = lines[0]?.replace(/^\$\s+/, '') ?? ''
  return first.length > 88 ? `${first.slice(0, 87)}…` : first
}

/** Display name for the agent making a call (`main` for the root session, else subagent name). */
function agentLabel(sessionId: string, rootSession: string, children?: Record<string, AgentInfo>): string {
  if (sessionId === rootSession) return 'main'
  const child = children?.[sessionId]
  if (child?.name) return child.name
  return sessionId.slice(0, 8)
}

export interface BatchApprovalCardProps {
  batch: SecretApprovalBatch
  now: number
  agents?: Record<string, AgentInfo>
  sessionTitle?: string
  allowSessionRemember: boolean
  onSeal(batchId: string): void
  /** Optional RPC override (used by tests); defaults to `useSecretShowApi()`. */
  secretApi?: SecretShowApi | null
}

export const BatchApprovalCard = memo(function BatchApprovalCard({
  batch,
  now,
  agents,
  sessionTitle,
  allowSessionRemember,
  onSeal,
  secretApi: secretApiOverride,
}: BatchApprovalCardProps) {
  const api = useApi()
  const connectedSecretApi = useSecretShowApi()
  const secretApi = secretApiOverride !== undefined ? secretApiOverride : connectedSecretApi

  // Track excluded secret IDs so any new arrivals during an open collect window default to selected.
  const [excluded, setExcluded] = useState<ReadonlySet<string>>(() => new Set())
  const [remember, setRemember] = useState(false)
  const [busy, setBusy] = useState(false)

  const chips = useMemo(() => computeChips(batch.approvals), [batch.approvals])
  const selectedIds = useMemo(() => {
    const out = new Set<string>()
    for (const c of chips) if (!excluded.has(c.id)) out.add(c.id)
    return out
  }, [chips, excluded])

  const calls = useMemo(() => computeCallStates(batch.approvals, selectedIds), [batch.approvals, selectedIds])
  const totalCalls = calls.length
  const willRunCount = useMemo(() => calls.filter((c) => c.willRun).length, [calls])
  const selectedSecretCount = selectedIds.size
  const partial = willRunCount < totalCalls

  // Reset the remember toggle whenever the checkbox hides so a hidden checked state can never leak.
  useEffect(() => {
    if (!allowSessionRemember || selectedSecretCount === 0) {
      setRemember(false)
    }
  }, [allowSessionRemember, selectedSecretCount])

  const secsLeft = batchWindowSecsLeft(batch, now)
  const elapsedSecs = batchWindowElapsedSecs(batch, now)
  const collecting = !batch.sealed && secsLeft > 0

  const { agentCount, subtitle } = useMemo(() => {
    const distinctSessions = new Set(batch.approvals.map((a) => a.session))
    const hasMain = distinctSessions.has(batch.rootSession)
    const subCount = distinctSessions.size - (hasMain ? 1 : 0)
    const scopeText =
      hasMain && subCount > 0
        ? `main session + ${subCount} subagent${subCount === 1 ? '' : 's'}`
        : subCount > 0
          ? `${subCount} subagent${subCount === 1 ? '' : 's'}`
          : 'main session'
    return {
      agentCount: Math.max(1, distinctSessions.size),
      subtitle: sessionTitle ? `${sessionTitle} · ${scopeText}` : scopeText,
    }
  }, [batch.approvals, batch.rootSession, sessionTitle])

  const toggleChip = (secretId: string) => {
    if (busy) return
    // TOCTOU protection: seal on first chip interaction so late arrivals open a fresh batch.
    if (!batch.sealed) onSeal(batch.id)
    setExcluded((prev) => {
      const next = new Set(prev)
      if (next.has(secretId)) next.delete(secretId)
      else next.add(secretId)
      return next
    })
  }

  const submit = async (mode: 'selected' | 'all' | 'deny_all') => {
    if (busy || totalCalls === 0) return
    if (!batch.sealed) onSeal(batch.id)
    setBusy(true)
    // Snapshot the exact rendered approval IDs before awaiting RPC.
    const renderedApprovals = batch.approvals
    const decisions = buildBatchDecisions(renderedApprovals, selectedIds, mode)
    const allowSecretIds =
      mode === 'all'
        ? chips.map((c) => c.id)
        : [
            ...new Set(
              calls
                .filter((c) => c.willRun)
                .flatMap((c) => c.secretReads.map((s) => s.id)),
            ),
          ]
    const sessionAllow: SessionSecretAllow | null =
      remember && allowSessionRemember && selectedSecretCount > 0 && mode !== 'deny_all' && allowSecretIds.length > 0
        ? { root_session: batch.rootSession, secret_ids: allowSecretIds }
        : null

    try {
      if (secretApi) {
        try {
          const result = await secretApi.resolveApprovalBatch(decisions, sessionAllow)
          for (const id of result.already_resolved) useApprovals.getState().resolve(id)
          if (mode === 'all') {
            toast.success(`Approved ${result.resolved.length} secret read${result.resolved.length === 1 ? '' : 's'}`)
          } else if (mode === 'deny_all') {
            toast(`Denied ${result.resolved.length} secret read${result.resolved.length === 1 ? '' : 's'}`)
          } else {
            const approvedCount = decisions.filter((d) => d.decision === 'allow').length
            const deniedCount = decisions.length - approvedCount
            toast.success(`Approved ${approvedCount} · denied ${deniedCount} ("excluded by owner")`)
          }
          return
        } catch (e) {
          if (!isSecretShowUnsupported(e)) throw e
        }
      }
      // Graceful fallback for an engine that does not yet advertise `resolve_approval_batch`.
      for (const d of decisions) {
        const ok = await api.resolve_approval(d.id, d.decision)
        if (!ok) useApprovals.getState().resolve(d.id)
      }
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section
      data-batch-approval-card={batch.id}
      aria-label={`Allow ${totalCalls} secret reads?`}
      className="my-2 min-w-0 max-w-[760px] rounded-xl border border-warning-border bg-layer-1 px-4 py-3.5 text-sm"
    >
      {collecting && (
        <div
          data-batch-collecting=""
          className="mb-2.5 flex items-center gap-2 rounded-lg bg-layer-2 px-2.5 py-1.5 text-xs text-fg-secondary"
        >
          <span className="size-2 shrink-0 animate-pulse rounded-full bg-amber-500" aria-hidden="true" />
          <span>
            Collecting — {totalCalls} reads from {agentCount} {agentCount === 1 ? 'agent' : 'agents'}
            {elapsedSecs > 0 ? ` in the last ${elapsedSecs} s` : ''} … · window closes in{' '}
            <strong className="font-semibold text-foreground tabular-nums">{secsLeft}</strong> s
          </span>
        </div>
      )}

      <div className="mb-2.5 flex items-center gap-2.5">
        <div className="grid size-[30px] shrink-0 place-items-center rounded-lg bg-layer-2">
          <Lock className="size-4 text-warning" aria-hidden="true" />
        </div>
        <div className="min-w-0 flex-1">
          <div className="font-semibold">Allow {totalCalls} secret reads?</div>
          <div className="truncate text-xs text-fg-secondary">{subtitle}</div>
        </div>
        <span className="shrink-0 rounded-full bg-layer-2 px-2 py-0.5 text-[11px] text-fg-secondary whitespace-nowrap">
          double: none
        </span>
      </div>

      <div className="mt-2 text-[11px] tracking-wider text-fg-secondary uppercase">
        Secrets requested — click a chip to exclude it
      </div>

      <div className="mt-1.5 mb-1 flex flex-wrap gap-1.5" role="group" aria-label="Secrets requested">
        {chips.map((chip) => {
          const on = selectedIds.has(chip.id)
          return (
            <button
              key={chip.id}
              type="button"
              role="checkbox"
              aria-checked={on}
              data-secret-chip={chip.id}
              disabled={busy}
              onClick={() => toggleChip(chip.id)}
              className={cn(
                'inline-flex cursor-pointer items-center gap-1.5 rounded-full border-[1.5px] py-1 pr-2.5 pl-1.5 text-[12.5px] transition-opacity select-none',
                on
                  ? 'border-primary bg-primary/10 text-foreground'
                  : 'border-border-subtle bg-transparent text-fg-secondary opacity-60 line-through',
              )}
            >
              <span
                className={cn(
                  'grid size-3.5 shrink-0 place-items-center rounded-full text-[10px]',
                  on ? 'bg-primary text-primary-foreground' : 'border-[1.5px] border-border-subtle bg-transparent text-transparent',
                )}
                aria-hidden="true"
              >
                <Check className="size-2.5 stroke-[3]" />
              </span>
              <span
                className="size-[7px] shrink-0 rounded-full"
                style={{ backgroundColor: sourceDotColor(chip.source) }}
                aria-hidden="true"
              />
              <span className="font-mono">{chip.label}</span>
              <span className="text-[10.5px] opacity-60 tabular-nums">×{chip.count}</span>
            </button>
          )
        })}
      </div>

      <div className="mt-2.5 border-t border-border-subtle">
        {calls.map(({ approval, secretReads, willRun }) => {
          const who = agentLabel(approval.session, batch.rootSession, agents)
          const summary = shortCallSummary(approval.tool, approval.args)
          const needLabels = secretReads.map((s) => s.label).join(' + ')
          return (
            <div
              key={approval.id}
              data-batch-call={approval.id}
              data-will-run={willRun ? 'true' : 'false'}
              className={cn(
                'grid grid-cols-[18px_1fr_auto] items-center gap-2 border-b border-border-subtle py-1.5 text-[12.5px]',
                !willRun && 'opacity-45',
              )}
            >
              <input type="checkbox" checked={willRun} readOnly disabled tabIndex={-1} aria-hidden="true" />
              <span className="min-w-0 wrap-anywhere">
                <span className="font-semibold">{who}</span>
                {' · '}
                <code className="rounded bg-layer-2 px-1 py-0.5 font-mono text-[11.5px]">{approval.tool}</code>
                {summary && <span className="ml-1 font-mono opacity-75">{summary}</span>}
                {needLabels && <span className="ml-1 opacity-60">— {needLabels}</span>}
              </span>
              <span className={cn('shrink-0 text-[11px] font-semibold', willRun ? 'text-success' : 'text-danger')}>
                {willRun ? 'will run' : 'will be denied'}
              </span>
            </div>
          )
        })}
      </div>

      <div className="mt-3 flex flex-wrap items-center gap-2">
        {allowSessionRemember && selectedSecretCount > 0 && (
          <label
            className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-fg-secondary"
            title="Waives the secret-read prompt for these secrets in this session. Mutating or destructive tools still ask for their own risk."
          >
            <input
              type="checkbox"
              data-session-remember=""
              checked={remember}
              disabled={busy}
              onChange={(e) => setRemember(e.target.checked)}
            />
            <span>Don&apos;t ask again for these secrets this session</span>
          </label>
        )}
        <span data-batch-summary="" className="ml-auto text-xs text-fg-secondary tabular-nums">
          {willRunCount} of {totalCalls} calls · {selectedSecretCount} of {chips.length} secrets
        </span>
      </div>

      <div className="mt-3 flex flex-wrap items-center gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={busy}
          onClick={() => void submit('deny_all')}
        >
          Deny all
        </Button>
        <span className="flex-1" />
        <Button
          type="button"
          variant={partial ? 'default' : 'outline'}
          size="sm"
          disabled={busy || willRunCount === 0 || willRunCount === totalCalls}
          onClick={() => void submit('selected')}
        >
          Approve selected ({willRunCount})
        </Button>
        <Button
          type="button"
          variant={!partial ? 'default' : 'outline'}
          size="sm"
          disabled={busy}
          onClick={() => void submit('all')}
        >
          Approve all {totalCalls}
        </Button>
      </div>
    </section>
  )
})
