import { useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ArrowUpRight, Check, Clock, ShieldAlert, ShieldPlus, X } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { SnoozeDismiss } from '@/components/attention/actions'
import { setItemError } from '@/components/attention/queries'
import { ToolSpinner } from '@/components/chat/Indicators'
import { ATTENTION_KEY, dropFromList } from '@/components/hud/queries'
import { usePickedMachine } from '@/components/settings/machine-target'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { notify as toast } from '@/lib/notify'
import { cn } from '@/lib/utils'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { type Entry, onTopic } from '@/store/sessions'
import {
  accessRequestsQueryKey,
  formatEnvError,
  remotePressTooltip,
  useAccessRequests,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useRemoteMachineLabel,
  useSessionOwnerEngine,
} from './api'
import {
  accessItemKindLabel,
  accessRequestIdFromAttentionId,
  accessRequestStatusMeta,
  formatAccessPrimitiveSummary,
  formatWidensLine,
  parseAccessRequestToolResult,
} from './helpers'
import type { AccessRequest, AccessRequestDecision, AccessRequestStatus } from './types'

type Tool = Extract<Entry, { kind: 'tool' }>

/** Subscribe to `environments.changed@1` + `roster.attention@1` so chat & inbox stay in sync. */
function useAccessRequestLiveSync(enabled: boolean) {
  const qc = useQueryClient()
  useEffect(() => {
    if (!enabled) return
    const refresh = () => {
      void qc.invalidateQueries({ queryKey: accessRequestsQueryKey })
    }
    const offEnv = onTopic(
      'environments.changed@1' as unknown as Parameters<typeof onTopic>[0],
      refresh,
    )
    const offAttention = onTopic('roster.attention@1', refresh)
    return () => {
      offEnv()
      offAttention()
    }
  }, [enabled, qc])
}

function StatusBadge({ status }: { status: AccessRequestStatus }) {
  const meta = accessRequestStatusMeta(status)
  const cls =
    meta.tone === 'success'
      ? 'border-success-border bg-success-bg text-success'
      : meta.tone === 'danger'
        ? 'border-danger-border bg-danger-bg text-danger'
        : 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300'
  return (
    <Badge variant="outline" className={cn('text-[11px] font-medium', cls)}>
      {meta.label}
    </Badge>
  )
}

/**
 * 232 §24.2 & §24.3: Deliverable chat card for `env_request_access` tool calls.
 * Displays requested items (metadata only), reason, widening chain, and three human-only buttons:
 * **Add to `<env>`** (primary), **This session only**, and **Deny** (with optional note).
 * Shares state with the Attention inbox — resolving here resolves the inbox item and vice versa.
 */
export function AccessRequestCard({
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
  const qc = useQueryClient()
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const failed = tool.result?.isError === true

  const receipt = useMemo(
    () => parseAccessRequestToolResult(tool.args, tool.result?.output),
    [tool.args, tool.result?.output],
  )

  useAccessRequestLiveSync(!running && !failed)
  const liveList = useAccessRequests({
    session,
    status: 'all',
    enabled: !running && !failed,
    engine: ownerEngine,
  })

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const liveReq = useMemo(() => {
    const rows = liveList.data ?? []
    if (receipt.request_id) {
      const exact = rows.find((r) => r.id === receipt.request_id)
      if (exact) return exact
    }
    return null
  }, [liveList.data, receipt.request_id])

  const [optimistic, setOptimistic] = useState<AccessRequest | null>(null)
  const [resolving, setResolving] = useState<AccessRequestDecision | null>(null)
  const [denyNote, setDenyNote] = useState('')
  const [showNoteInput, setShowNoteInput] = useState(false)

  const current: {
    id: string
    env: string
    items: AccessRequest['items']
    adds: AccessRequest['adds']
    widens: string[]
    reason: string
    status: AccessRequestStatus
    note: string | null
  } = optimistic
    ? {
        id: optimistic.id,
        env: optimistic.env,
        items: optimistic.items,
        adds: optimistic.adds,
        widens: optimistic.widens,
        reason: optimistic.reason,
        status: optimistic.status,
        note: optimistic.note ?? null,
      }
    : liveReq
      ? {
          id: liveReq.id,
          env: liveReq.env,
          items: liveReq.items,
          adds: liveReq.adds,
          widens: liveReq.widens,
          reason: liveReq.reason,
          status: liveReq.status,
          note: liveReq.note ?? null,
        }
      : {
          id: receipt.request_id,
          env: receipt.env,
          items: receipt.items,
          adds: receipt.adds,
          widens: receipt.widens,
          reason: receipt.reason,
          status: receipt.status,
          note: receipt.note ?? null,
        }

  const widensLine = useMemo(
    () => formatWidensLine(current.env, current.widens),
    [current.env, current.widens],
  )
  const widensParent = current.widens.length > 1

  const resolve = async (decision: AccessRequestDecision) => {
    if (!api || !current.id || resolving) return
    setResolving(decision)
    try {
      const note = decision === 'deny' ? denyNote.trim() || null : null
      const updated = await api.resolve_access_request(current.id, decision, note)
      setOptimistic(updated)
      dropFromList(qc, [`env_access:${updated.id}`])
      void qc.invalidateQueries({ queryKey: ATTENTION_KEY })
      invalidate(updated.env, session)
      for (const w of updated.widens) {
        if (w !== updated.env) invalidate(w)
      }
      if (decision === 'add') {
        toast.success(
          updated.widens.length > 1
            ? `Added access to ${updated.widens.join(' -> ')}`
            : `Added access to ${updated.env}`,
        )
      } else if (decision === 'session') {
        toast.success(`Granted access for this session only (${updated.env})`)
      } else {
        toast.info(`Denied access request for ${updated.env}`)
      }
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setResolving(null)
    }
  }

  return (
    <div
      data-access-request-card={current.id || undefined}
      className="my-2 min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1 text-sm"
    >
      {/* Header */}
      <div className="flex flex-wrap items-center gap-2 border-b border-border-subtle px-3.5 py-2.5">
        <ShieldPlus className="size-4 shrink-0 text-fg-secondary" />
        <span className="font-medium text-foreground">
          Access request{current.env ? `: ${current.env}` : ''}
        </span>
        {(running || resolving !== null) && <ToolSpinner />}
        <div className="ml-auto flex items-center gap-1.5">
          {failed ? (
            <Badge variant="outline" className="border-danger-border bg-danger-bg text-[11px] font-medium text-danger">
              failed
            </Badge>
          ) : (
            <StatusBadge status={current.status} />
          )}
        </div>
      </div>

      {/* Reason */}
      {current.reason && (
        <p className="border-b border-border-subtle px-3.5 py-2 text-xs text-fg-secondary">
          {current.reason}
        </p>
      )}

      {/* Tool error */}
      {failed && tool.result && (
        <div className="px-3.5 py-2.5 font-mono text-xs text-danger wrap-anywhere whitespace-pre-wrap">
          {tool.result.output}
        </div>
      )}

      {/* Requested items */}
      {!failed && current.items.length > 0 && (
        <ul className="divide-y divide-border-subtle border-b border-border-subtle">
          {current.items.map((item) => (
            <li key={`${item.kind}:${item.name}`} className="flex flex-wrap items-center gap-2 px-3.5 py-2 text-xs">
              <Badge variant="outline" className="shrink-0 text-[10px] font-normal text-fg-secondary">
                {accessItemKindLabel(item.kind)}
              </Badge>
              <span className="font-mono font-medium text-foreground break-all">{item.name}</span>
              {item.detail && (
                <span className="text-fg-tertiary">{item.detail}</span>
              )}
            </li>
          ))}
        </ul>
      )}

      {/* Widens chain line */}
      {!failed && widensLine && (
        <div
          className={cn(
            'flex items-center gap-2 border-b border-border-subtle px-3.5 py-2 text-xs',
            widensParent
              ? 'bg-amber-500/8 text-amber-800 dark:text-amber-300'
              : 'text-fg-secondary',
          )}
        >
          {widensParent && <ShieldAlert className="size-3.5 shrink-0" />}
          <span>{widensLine}</span>
        </div>
      )}

      {/* Concrete primitives preview */}
      {!failed && current.adds.length > 0 && (
        <div className="flex flex-wrap gap-1.5 border-b border-border-subtle bg-layer-2/30 px-3.5 py-2">
          {current.adds.map((prim, idx) => (
            <span
              key={idx}
              className="rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-[11px] text-fg-secondary"
            >
              {formatAccessPrimitiveSummary(prim)}
            </span>
          ))}
        </div>
      )}

      {/* Resolution summary when resolved */}
      {!failed && current.status !== 'pending' && (
        <div
          className={cn(
            'flex flex-wrap items-center gap-2 px-3.5 py-2 text-xs',
            current.status === 'denied'
              ? 'bg-danger-bg/40 text-danger'
              : 'bg-success-bg/40 text-success',
          )}
        >
          {current.status === 'denied' ? (
            <X className="size-3.5 shrink-0" />
          ) : (
            <Check className="size-3.5 shrink-0" />
          )}
          <span>
            {current.status === 'added'
              ? current.widens.length > 1
                ? `Added and approved on ${current.widens.join(' -> ')}`
                : `Added and approved on ${current.env}`
              : current.status === 'session'
                ? 'Granted for this session only (ends with session or toggle-off)'
                : current.note
                  ? `Denied — ${current.note}`
                  : 'Denied'}
          </span>
        </div>
      )}

      {/* Footer actions (human press only) */}
      {!failed && !running && (
        <div className="flex flex-col gap-2 px-3.5 py-2.5">
          {!readOnly && current.status === 'pending' && current.id && (
            <>
              {showNoteInput && (
                <div className="flex items-center gap-2">
                  <Input
                    value={denyNote}
                    onChange={(e) => setDenyNote(e.target.value)}
                    placeholder="Optional note for the agent (returned on Deny)…"
                    className="h-8 text-xs"
                    aria-label="Deny note"
                    disabled={resolving !== null}
                  />
                </div>
              )}
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  disabled={resolving !== null || !api || isRemoteOwner}
                  title={remoteTip}
                  onClick={() => void resolve('add')}
                >
                  <Check className="size-3.5" />
                  {resolving === 'add'
                    ? 'Adding…'
                    : `Add to ${current.env || 'environment'}`}
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={resolving !== null || !api || isRemoteOwner}
                  title={remoteTip}
                  onClick={() => void resolve('session')}
                >
                  <Clock className="size-3.5" />
                  {resolving === 'session' ? 'Granting…' : 'This session only'}
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  className="text-danger hover:bg-danger-bg hover:text-danger"
                  disabled={resolving !== null || !api || isRemoteOwner}
                  title={remoteTip}
                  onClick={() => void resolve('deny')}
                >
                  <X className="size-3.5" />
                  {resolving === 'deny' ? 'Denying…' : 'Deny'}
                </Button>
                {!showNoteInput && !isRemoteOwner && (
                  <button
                    type="button"
                    className="text-[11px] text-fg-tertiary hover:text-foreground hover:underline"
                    onClick={() => setShowNoteInput(true)}
                  >
                    + note
                  </button>
                )}
                {isRemoteOwner && (
                  <span className="text-[11px] text-fg-tertiary">
                    Open on {ownerLabel} to respond
                  </span>
                )}
                {current.env && (
                  <Button size="sm" variant="ghost" asChild className="ml-auto">
                    <Link to="/settings/environments/$name" params={{ name: current.env }} onClick={selectOwnerMachine}>
                      Inspect
                      <ArrowUpRight className="size-3" />
                    </Link>
                  </Button>
                )}
              </div>
            </>
          )}
          {(readOnly || current.status !== 'pending' || !current.id) && current.env && (
            <div className="flex items-center gap-2">
              <Button size="sm" variant="outline" asChild>
                <Link to="/settings/environments/$name" params={{ name: current.env }} onClick={selectOwnerMachine}>
                  Inspect {current.env}
                  <ArrowUpRight className="size-3" />
                </Link>
              </Button>
              <span className="ml-auto text-[11px] text-fg-tertiary">
                agent: env_request_access
              </span>
            </div>
          )}
        </div>
      )}
    </div>
  )
}

/**
 * 232 §24.2 & §24.3: Inline renderer for `env_access:<id>` items in the Attention inbox (`Card.tsx`).
 * Reuses the exact same `resolve_access_request` RPC and invalidates both Attention and chat caches
 * so resolving in either place resolves both. Never toasts (reports errors inline via `setItemError`).
 */
export function AccessRequestInboxItem({
  item,
  onResolved,
}: {
  item: AttentionItem
  onResolved?: () => void
}) {
  const requestId = accessRequestIdFromAttentionId(item.id)
  const ownerEngine = useSessionOwnerEngine(item.session)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const isRemoteOwner = ownerEngine !== null
  const remoteTip = isRemoteOwner ? remotePressTooltip(ownerLabel) : undefined
  const api = useOptionalEnvironmentsApi(ownerEngine)
  const invalidate = useInvalidateEnvironments()
  const qc = useQueryClient()

  useAccessRequestLiveSync(requestId !== null)
  const pendingRows = useAccessRequests({ status: 'pending', enabled: requestId !== null, engine: ownerEngine })
  const req = useMemo(
    () => (requestId ? pendingRows.data?.find((r) => r.id === requestId) ?? null : null),
    [pendingRows.data, requestId],
  )

  const [resolving, setResolving] = useState<AccessRequestDecision | null>(null)
  const [noteOpen, setNoteOpen] = useState(false)
  const [note, setNote] = useState('')

  const widensLine = useMemo(
    () => (req ? formatWidensLine(req.env, req.widens) : null),
    [req],
  )

  const resolve = async (decision: AccessRequestDecision) => {
    if (!api || !requestId || resolving) return
    setResolving(decision)
    setItemError([item.id], null)
    try {
      const updated = await api.resolve_access_request(
        requestId,
        decision,
        decision === 'deny' ? note.trim() || null : null,
      )
      dropFromList(qc, [item.id])
      void qc.invalidateQueries({ queryKey: ATTENTION_KEY })
      invalidate(updated.env, updated.session)
      for (const w of updated.widens) {
        if (w !== updated.env) invalidate(w)
      }
      onResolved?.()
    } catch (e) {
      setItemError([item.id], formatEnvError(e, ownerLabel))
    } finally {
      setResolving(null)
    }
  }

  const targetEnv = req?.env ?? 'environment'

  return (
    <div className="mt-1 flex flex-col gap-1.5" data-access-request-inbox={requestId ?? undefined}>
      {req && req.items.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {req.items.map((it) => (
            <span
              key={`${it.kind}:${it.name}`}
              className="inline-flex items-center gap-1 rounded border border-border-subtle bg-layer-1 px-1.5 py-0.5 text-[11px]"
            >
              <span className="text-fg-tertiary">{accessItemKindLabel(it.kind)}</span>
              <span className="font-mono font-medium text-foreground">{it.name}</span>
            </span>
          ))}
        </div>
      )}
      {widensLine && (
        <p
          className={cn(
            'text-[11px]',
            req && req.widens.length > 1
              ? 'font-medium text-amber-700 dark:text-amber-300'
              : 'text-fg-secondary',
          )}
        >
          {widensLine}
        </p>
      )}
      {noteOpen && (
        <Input
          value={note}
          onChange={(e) => setNote(e.target.value)}
          placeholder="Optional note returned on Deny…"
          className="h-7 text-xs"
          aria-label="Deny note"
          disabled={resolving !== null}
        />
      )}
      <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
        <Button
          size="xs"
          disabled={resolving !== null || !api || !requestId || isRemoteOwner}
          title={remoteTip}
          onClick={() => void resolve('add')}
        >
          {resolving === 'add' ? 'Adding…' : `Add to ${targetEnv}`}
        </Button>
        <Button
          size="xs"
          variant="outline"
          disabled={resolving !== null || !api || !requestId || isRemoteOwner}
          title={remoteTip}
          onClick={() => void resolve('session')}
        >
          {resolving === 'session' ? 'Granting…' : 'This session only'}
        </Button>
        <Button
          size="xs"
          variant="outline"
          className="text-danger hover:bg-danger-bg hover:text-danger"
          disabled={resolving !== null || !api || !requestId || isRemoteOwner}
          title={remoteTip}
          onClick={() => void resolve('deny')}
        >
          {resolving === 'deny' ? 'Denying…' : 'Deny'}
        </Button>
        {!noteOpen && !isRemoteOwner && (
          <button
            type="button"
            className="text-[11px] text-fg-tertiary hover:text-foreground hover:underline"
            onClick={() => setNoteOpen(true)}
          >
            + note
          </button>
        )}
        {isRemoteOwner && (
          <span className="text-[11px] text-fg-tertiary">Open on {ownerLabel} to respond</span>
        )}
        <SnoozeDismiss item={item} size="xs" onResolved={onResolved} />
      </div>
    </div>
  )
}
