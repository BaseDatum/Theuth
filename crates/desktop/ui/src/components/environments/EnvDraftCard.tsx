import { Link } from '@tanstack/react-router'
import { Check, ExternalLink, Layers } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { ToolSpinner } from '@/components/chat/Indicators'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { usePickedMachine } from '@/components/settings/machine-target'
import { notify as toast } from '@/lib/notify'
import type { Entry } from '@/store/sessions'
import {
  formatEnvError,
  remotePressTooltip,
  useEnvironmentsList,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useRemoteMachineLabel,
  useSessionOwnerEngine,
} from './api'
import { EnvChecksBadge, EnvColorDot, EnvFenceBadge, EnvRulesBadge, EnvSandboxedBadge, EnvStatusBadge } from './Badges'
import { parseEnvDraftResult, summarizePrimitiveCounts } from './helpers'
import type { EnvironmentSummary } from './types'

type Tool = Extract<Entry, { kind: 'tool' }>

/**
 * 232 §10 + mock §3: Deliverable chat card for `env_draft` tool calls.
 * Lists proposed draft environments in a compact table with primitives summary, policy badges,
 * check indicators, Inspect links, and human-only Approve / Dismiss buttons.
 */
export function EnvDraftCard({
  tool,
  session,
  readOnly,
}: {
  tool: Tool
  session: string
  readOnly?: boolean
}) {
  const ownerEngine = useSessionOwnerEngine(session)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const isRemoteOwner = ownerEngine !== null
  const remoteTip = isRemoteOwner ? remotePressTooltip(ownerLabel) : undefined
  const api = useOptionalEnvironmentsApi(ownerEngine)
  const invalidate = useInvalidateEnvironments()
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const failed = tool.result?.isError === true

  const receipt = useMemo(
    () => parseEnvDraftResult(tool.args, tool.result?.output),
    [tool.args, tool.result?.output],
  )

  const liveList = useEnvironmentsList(!running && !failed, ownerEngine)

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  // Merge live summaries (so status updates to `approved` right after pressing Approve) with receipt snapshots.
  const rows = useMemo(() => {
    const liveMap = new Map((liveList.data ?? []).map((e) => [e.name, e]))
    const receiptMap = new Map(receipt.drafts.map((e) => [e.name, e]))
    const names = receipt.names.length > 0 ? receipt.names : receipt.drafts.map((d) => d.name)
    return names.map((name): { name: string; summary: EnvironmentSummary | null } => ({
      name,
      summary: liveMap.get(name) ?? receiptMap.get(name) ?? null,
    }))
  }, [liveList.data, receipt])

  const unapprovedNames = useMemo(
    () => rows.filter((r) => !r.summary || r.summary.status !== 'approved').map((r) => r.name),
    [rows],
  )

  const [selected, setSelected] = useState<Set<string>>(() => new Set(unapprovedNames))
  const [approving, setApproving] = useState(false)
  const [dismissed, setDismissed] = useState(false)

  // Seed selection as rows arrive (without clobbering manual unchecked selections unless names changed).
  const namesKey = rows.map((r) => r.name).join(',')
  useEffect(() => {
    setSelected(new Set(unapprovedNames))
  }, [namesKey])

  const toggleRow = (name: string) => {
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(name)) next.delete(name)
      else next.add(name)
      return next
    })
  }

  const pendingToApprove = unapprovedNames.filter((n) => selected.has(n))

  const approveSelected = async () => {
    if (!api || pendingToApprove.length === 0) return
    setApproving(true)
    const approved: string[] = []
    try {
      for (const name of pendingToApprove) {
        await api.approve_environment(name)
        approved.push(name)
        invalidate(name)
      }
      toast.success(
        approved.length === 1
          ? `Approved environment ${approved[0]}`
          : `Approved ${approved.length} environments`,
      )
    } catch (e) {
      if (approved.length > 0) invalidate()
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setApproving(false)
    }
  }

  const allApproved = rows.length > 0 && unapprovedNames.length === 0
  const firstName = rows[0]?.name

  return (
    <div className="my-2 min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1 text-sm">
      {/* Header matching mock §3 */}
      <div className="flex flex-wrap items-center gap-2 border-b border-border-subtle px-3.5 py-2.5">
        <Layers className="size-4 shrink-0 text-fg-secondary" />
        <span className="font-medium text-foreground">
          {rows.length === 1
            ? `Draft environment: ${rows[0]?.summary?.title ?? rows[0]?.name}`
            : rows.length > 1
              ? `${rows.length} draft environments`
              : 'Draft environment'}
        </span>
        {running && <ToolSpinner />}
        <div className="ml-auto flex items-center gap-1.5">
          {allApproved ? (
            <Badge variant="outline" className="border-success-border bg-success-bg text-[11px] font-medium text-success">
              approved
            </Badge>
          ) : failed ? (
            <Badge variant="outline" className="border-danger-border bg-danger-bg text-[11px] font-medium text-danger">
              failed
            </Badge>
          ) : (
            <Badge variant="outline" className="text-[11px] font-normal text-fg-secondary">
              draft · awaiting approval
            </Badge>
          )}
        </div>
      </div>

      {receipt.summary && (
        <p className="border-b border-border-subtle px-3.5 py-2 text-xs text-fg-secondary">
          {receipt.summary}
        </p>
      )}

      {failed && tool.result && (
        <div className="px-3.5 py-2.5 font-mono text-xs text-danger wrap-anywhere whitespace-pre-wrap">
          {tool.result.output}
        </div>
      )}

      {!failed && rows.length > 0 && (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-left text-xs">
            <thead>
              <tr className="border-b border-border-subtle text-[11px] font-medium text-fg-tertiary">
                {!readOnly && <th className="w-8 py-2 pl-3.5 pr-1" />}
                <th className="px-2.5 py-2">Environment</th>
                <th className="px-2.5 py-2">Primitives</th>
                <th className="px-2.5 py-2">Policy</th>
                <th className="px-2.5 py-2">Checks</th>
                <th className="py-2 pr-3.5 pl-2 text-right">Status</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-border-subtle">
              {rows.map(({ name, summary }) => {
                const isApproved = summary?.status === 'approved'
                return (
                  <tr key={name} className="align-middle hover:bg-layer-2/40">
                    {!readOnly && (
                      <td className="py-2 pl-3.5 pr-1">
                        {isApproved ? (
                          <Check className="size-3.5 text-success" aria-label="Approved" />
                        ) : (
                          <input
                            type="checkbox"
                            aria-label={`Select ${name}`}
                            checked={selected.has(name)}
                            disabled={approving || dismissed || isRemoteOwner}
                            onChange={() => toggleRow(name)}
                            className="size-3.5 accent-foreground"
                          />
                        )}
                      </td>
                    )}
                    <td className="px-2.5 py-2">
                      <Link
                        to="/vault/environments/$name"
                        params={{ name }}
                        onClick={selectOwnerMachine}
                        className="inline-flex items-center gap-1.5 font-medium text-foreground hover:underline"
                      >
                        {summary && <EnvColorDot color={summary.color} />}
                        <span>{summary?.title ?? name}</span>
                      </Link>
                      {summary && summary.title !== name && (
                        <div className="font-mono text-[10px] text-fg-tertiary">{name}</div>
                      )}
                    </td>
                    <td className="px-2.5 py-2 text-fg-secondary">
                      {summary ? summarizePrimitiveCounts(summary.primitive_counts) : '—'}
                    </td>
                    <td className="px-2.5 py-2">
                      {summary ? (
                        <div className="flex flex-wrap items-center gap-1">
                          <EnvSandboxedBadge guard={summary.guard} />
                          <EnvRulesBadge rules={summary.rules} />
                          <EnvFenceBadge fence={summary.fence} />
                        </div>
                      ) : (
                        '—'
                      )}
                    </td>
                    <td className="px-2.5 py-2">
                      {summary ? <EnvChecksBadge passed={summary.checks_passed} /> : '—'}
                    </td>
                    <td className="py-2 pr-3.5 pl-2 text-right">
                      <EnvStatusBadge status={summary?.status ?? 'draft'} />
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}

      {/* Footer matching mock §3 */}
      {!failed && !running && (
        <div className="flex flex-wrap items-center gap-2 border-t border-border-subtle px-3.5 py-2.5">
          {!readOnly && !allApproved && !dismissed && (
            <>
              <Button
                size="sm"
                disabled={approving || pendingToApprove.length === 0 || isRemoteOwner || !api}
                title={remoteTip}
                onClick={() => void approveSelected()}
              >
                <Check className="size-3.5" />
                {approving
                  ? 'Approving…'
                  : pendingToApprove.length <= 1
                    ? 'Approve'
                    : `Approve ${pendingToApprove.length} environments`}
              </Button>
              <Button size="sm" variant="ghost" disabled={approving} onClick={() => setDismissed(true)}>
                Dismiss
              </Button>
            </>
          )}
          {dismissed && !allApproved && (
            <span className="text-xs text-fg-tertiary">
              Dismissed ·{' '}
              <button type="button" className="text-fg-accent hover:underline" onClick={() => setDismissed(false)}>
                Show actions
              </button>
            </span>
          )}
          {firstName && (
            <Button size="sm" variant="outline" asChild>
              <Link to="/vault/environments/$name" params={{ name: firstName }} onClick={selectOwnerMachine}>
                <ExternalLink className="size-3" /> Inspect
              </Link>
            </Button>
          )}
          <span className="ml-auto text-[11px] text-fg-tertiary">
            agent: env_draft
            {allApproved
              ? ' · ready to toggle from +'
              : isRemoteOwner
                ? ` · open on ${ownerLabel} to approve`
                : ' · human approval required'}
          </span>
        </div>
      )}
    </div>
  )
}
