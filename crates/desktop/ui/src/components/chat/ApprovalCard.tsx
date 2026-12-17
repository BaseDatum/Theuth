import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AlertCircle, AlertTriangle, Sparkles } from 'lucide-react'
import { Fragment, memo, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet'
import {
  alwaysAskWhyText,
  environmentAlwaysAskName,
  environmentAlwaysAskNames,
  setAlwaysAsk,
  useInvalidateAlwaysAsk,
  type AnyAlwaysAskWhy,
} from '@/lib/always-ask'
import {
  type ApprovalUxApi,
  useApprovalUxApi,
  useApprovalUxMethod,
  useApprovalUxSettings,
} from '@/lib/approval-ux-wire'
import { ASK_ALL_BAND_CLASS } from '@/components/environments/Badges'
import {
  formatEnvError,
  remotePressTooltip,
  useAllowPatternsSupport,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useSessionEnvironments,
  useSessionOwnerEngine,
} from '@/components/environments/api'
import { POLICY_RULES_LABEL, extractAllowPatternPrefix } from '@/components/environments/helpers'
import { usePickedMachine } from '@/components/settings/machine-target'
import { cn } from '@/lib/utils'
import { chatName } from '@/lib/attach'
import { describe } from '@/lib/describe'
import { useEngineLabel } from '@/lib/owner'
import { queryKeys, useApi } from '@/lib/rpc'
import type { ApprovalRequested } from "@/rpc/bindings/event.rpc_2estream.output"
import type { Decision } from "@/rpc/bindings/event.tools_2eapproval_2dresolved.output"
import type { Risk } from "@/rpc/bindings/method.agent.output"
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import { useApprovalExplain } from '@/store/approval-explain'
import { useApprovalGroups } from '@/store/approval-groups'
import { useApprovals } from '@/store/approvals'
import { useSecretApprovalBatches } from '@/store/secret-batch'
import { ApprovalGroupCard } from './ApprovalGroupCard'
import { BatchApprovalCard } from './BatchApprovalCard'
import { DoubleCard, DoubleChip, preselect, useDoubleCard } from './DoubleChip'
import { SharePublishApproval } from '@/components/public-share/SharePublishApproval'
import { EnvRequestApproval } from '@/components/environments/EnvRequestCard'
import { GuestAskedLine } from '@/components/chatshare/GuestMessage'

const RISK: Record<Risk, string> = {
  read_only: 'read-only',
  mutating: 'mutating',
  destructive: 'destructive',
}

/** 183 W-6: the owner's `approval_timeout_secs` default; the event carries no deadline, so the card counts from when it
 * arrived live (`store/approvals` `arrived`; 183 R1: a snapshot or refocus replay has no arrival, so no deadline).
 * ponytail: assumes the owner kept the 300 s default; an engine-sent deadline replaces this. */
const OWNER_TIMEOUT_MS = 300_000

/** §12.3 / mock panel 3: `mutating · relayed from cloud-1 · denies at 11:47` under a card whose owner is elsewhere. */
export function relayedLine(risk: Risk, owner: string, deadline: number | null): string {
  if (deadline === null) return `${RISK[risk]} · relayed from ${owner}`
  const at = new Date(deadline).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
  return `${RISK[risk]} · relayed from ${owner} · denies at ${at}`
}

const NIL_SESSION = '00000000-0000-0000-0000-000000000000'

/** 219 §6.1: whether a non-always-ask card offers "Always ask for <tool>". Not on a human-only card (already the human's),
 * not without a chat to mark (the nil session), not on the removal card itself, and not on an ACP title (`rm -rf build`)
 * that no registry entry can match. */
export function offersAlwaysAsk(approval: ApprovalRequested): boolean {
  return !approval.always_ask && !approval.human_only && approval.session !== NIL_SESSION
    && approval.tool !== 'always_ask.remove' && !/\s/.test(approval.tool)
}

/** 232 M10: Turning an active environment off from its approval card must also deny the pending approval. */
export async function turnOffEnvAndDeny(opts: {
  turnOff: () => Promise<unknown>
  invalidate: () => void
  deny: () => Promise<unknown>
  onTurnedOff?: () => void
}): Promise<void> {
  await opts.turnOff()
  opts.invalidate()
  opts.onTurnedOff?.()
  await opts.deny()
}

/** `approval: tool (risk)`, the described arguments, Allow / Deny. Rendered at the tool row or at the transcript's end.
 * 126 §10: the double's chip beside the title; at L1 its choice is the filled button; at L2 the whole card takes over.
 * 183 §12.3: a session owned elsewhere reads `<owner> asks: tool` with the relayed line; the answer forwards.
 * 219 §6.1: an always-ask call is the human's alone (an `always ask` badge, no double chip); any other card offers to
 * make its tool always ask in this chat. */
export const ApprovalCard = memo(function ApprovalCard({
  approval,
  uxApi: uxApiOverride,
}: {
  approval: ApprovalRequested
  /** Optional RPC override (used by tests); defaults to connected approval-ux API. */
  uxApi?: ApprovalUxApi | null
}) {
  const canQuery1 = useQuerySupport(["list_sessions"])
  const api = useApi()
  const connectedUxApi = useApprovalUxApi()
  const uxApi = uxApiOverride !== undefined ? uxApiOverride : connectedUxApi
  const canExplainMethod = useApprovalUxMethod('explain_approvals')
  const canExplain = uxApiOverride !== undefined ? uxApiOverride !== null : canExplainMethod && uxApi !== null
  const { settings: uxSettings } = useApprovalUxSettings()
  const explanation = useApprovalExplain((s) => s.byId[approval.id])
  const markExplaining = useApprovalExplain((s) => s.markExplaining)
  // The card's session decides: owner ≠ this engine → relayed (`list_sessions` is the sidebar's warm cache).
  const sessions = useQuery({ enabled: canQuery1, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const row = sessions.data?.find((s) => s.id === approval.session)
  const owner = useEngineLabel(row?.owner ?? '')
  const relayed = !!row && !row.here
  // Read, not subscribed: the arrival is set before the card exists and only pruned when it goes.
  const arrived = useApprovals.getState().arrived.get(approval.id)
  const deadline = arrived === undefined ? null : arrived + OWNER_TIMEOUT_MS
  const [busy, setBusy] = useState(false)
  const [turningEnvOff, setTurningEnvOff] = useState(false)
  const [allowingPattern, setAllowingPattern] = useState(false)
  const [marked, setMarked] = useState(false)
  const canMark = useQuerySupport(['set_always_ask'])
  const canAllowPattern = useAllowPatternsSupport()
  const refetchAlwaysAsk = useInvalidateAlwaysAsk()
  const double = useDoubleCard([approval.id])
  const always = approval.always_ask === true
  const why = approval.always_ask_why as AnyAlwaysAskWhy | null | undefined
  const envNames = environmentAlwaysAskNames(why)
  const envName = environmentAlwaysAskName(why) || envNames[0] || null
  const allowPrefix =
    envName && approval.risk !== 'destructive' && approval.session !== NIL_SESSION
      ? extractAllowPatternPrefix(approval.tool, approval.args)
      : null
  const ownerEngine = useSessionOwnerEngine(approval.session)
  const isRemoteOwner = ownerEngine !== null
  const envApi = useOptionalEnvironmentsApi(ownerEngine)
  const sessionEnvApi = useOptionalEnvironmentsApi()
  const invalidateEnvs = useInvalidateEnvironments()
  const sessionEnvs = useSessionEnvironments(approval.session, !!envName && approval.session !== NIL_SESSION)
  const activeByName = new Map((sessionEnvs.data?.active ?? []).map((e) => [e.name, e]))
  const envActive = envName ? activeByName.get(envName) : undefined
  const envRuleLabel = envActive ? POLICY_RULES_LABEL[envActive.rules] : 'ask all'
  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }
  // L1+: the double's pick is the filled button (the model has no `recommended` on an approval); it never answers always-ask.
  const pick = always ? null : preselect(double.prediction, ['Allow', 'Deny'])
  const retryExplain = () => {
    if (!uxApi) return
    markExplaining(approval.id, approval.session)
    void uxApi
      .explainApprovals({ approval_ids: [approval.id], mode: 'each', force: true })
      .catch((e) => toast.error(e instanceof Error ? e.message : String(e)))
  }
  const decide = async (decision: Decision) => {
    setBusy(true)
    try {
      if (!(await api.resolve_approval(approval.id, decision))) {
        // Decided elsewhere and the `ApprovalResolved` was missed: the tool row carries the outcome.
        useApprovals.getState().resolve(approval.id)
        toast.error('the approval was already decided')
      }
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }
  // Adding is never gated (219 §2.4), so no confirm; only this chat's scope is offered here.
  const mark = async () => {
    try {
      await setAlwaysAsk(api, approval.session, approval.tool, true)
      setMarked(true)
      void refetchAlwaysAsk()
      toast(`${approval.tool} always asks in this chat`)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  const allowPatternForHour = async () => {
    if (!envApi || !envName || !allowPrefix || approval.session === NIL_SESSION || approval.risk === 'destructive') return
    setAllowingPattern(true)
    try {
      await envApi.add_env_allow_pattern(approval.session, envName, allowPrefix, 3600)
      invalidateEnvs(envName, approval.session)
      await decide('allow')
      toast.success(`Allowed "${allowPrefix}" in ${envName} for 1 h`)
    } catch (e) {
      toast.error(formatEnvError(e, owner))
    } finally {
      setAllowingPattern(false)
    }
  }
  const turnEnvOff = async () => {
    if (!sessionEnvApi || !envName || approval.session === NIL_SESSION) return
    setTurningEnvOff(true)
    try {
      await turnOffEnvAndDeny({
        turnOff: () => sessionEnvApi.set_session_environments(approval.session, envName, false),
        invalidate: () => invalidateEnvs(envName, approval.session),
        onTurnedOff: () => toast(`Turned off environment ${envName}`),
        deny: () => decide('deny'),
      })
    } catch (e) {
      toast.error(formatEnvError(e, owner))
    } finally {
      setTurningEnvOff(false)
    }
  }
  // 210 §7.3: human-only, so no double chip; the share layout replaces the generic argument dump.
  if (approval.tool === 'share_publish') return <SharePublishApproval args={approval.args} busy={busy} decide={(d) => void decide(d)} />
  // 232 §8 / mock §4: human-only one-press environment activation card replaces the generic JSON dump.
  if (approval.tool === 'env_request' || approval.tool === 'env.activate') {
    return <EnvRequestApproval args={approval.args} session={approval.session} busy={busy} decide={(d) => void decide(d)} />
  }
  const cautionPrefix = explanation?.caution?.replace(/:+\s*$/, '').trim() || null
  const body = (
    <>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <div className={cn('font-medium', envName ? 'text-orange-800 dark:text-orange-300' : 'text-warning')}>
          {relayed ? `${owner} asks: ${approval.tool}` : `approval: ${approval.tool} (${RISK[approval.risk]})`}
        </div>
        {always ? (
          <Badge variant="outline" className={cn('font-normal', envName ? 'border-orange-600/50 text-orange-800 dark:text-orange-300' : 'text-warning')}>
            always ask
          </Badge>
        ) : (
          <DoubleChip ids={[approval.id]} />
        )}
      </div>
      {relayed && <div className="mt-0.5 text-xs text-fg-secondary">{relayedLine(approval.risk, owner, deadline)}</div>}
      <GuestAskedLine approval={approval} />
      {envNames.length > 0 && (
        <div data-env-approval-uses="" className="mt-0.5 text-xs text-fg-secondary">
          {`Asked because this call uses ${envNames.join(', ')}.`}
        </div>
      )}
      {always && why && (
        <div data-always-ask-why="" className="mt-0.5 text-xs text-fg-secondary">
          {alwaysAskWhyText(why, approval.tool)}
        </div>
      )}
      <pre className="mt-1 max-w-full overflow-x-auto font-mono text-xs leading-5 text-fg-secondary whitespace-pre-wrap">
        {describe(approval.tool, approval.args).join('\n')}
      </pre>
      {/* 239: single-card plain-language explanation states 1-6 (buttons below are never blocked). */}
      {explanation?.state === 'explaining' && (
        <div
          data-approval-explain="explaining"
          className="mt-2 flex min-h-[19px] items-start gap-2 text-[13px] leading-[1.45]"
        >
          <Sparkles className="mt-0.5 size-3.5 shrink-0 text-fg-secondary opacity-70" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <span className="text-xs text-fg-secondary">Explaining…</span>
            <div className="mt-1.5 h-2.5 w-[72%] animate-pulse rounded-full bg-fg-primary/10" aria-hidden="true" />
          </div>
        </div>
      )}
      {explanation?.state === 'ready' && explanation.text && (
        <div
          data-approval-explain={cautionPrefix ? 'caution' : 'ready'}
          className={`mt-2 flex min-h-[19px] items-start gap-2 text-[13px] leading-[1.45] ${cautionPrefix ? 'text-danger' : 'text-foreground'}`}
        >
          {cautionPrefix ? (
            <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
          ) : (
            <Sparkles className="mt-0.5 size-3.5 shrink-0 text-fg-secondary opacity-70" aria-hidden="true" />
          )}
          <div className="min-w-0 flex-1">
            {cautionPrefix && <strong className="font-semibold">{cautionPrefix}: </strong>}
            <span>{explanation.text}</span>
            <span className="ml-1.5 whitespace-nowrap text-[11px] text-fg-secondary">
              {explanation.source || 'title model'}
            </span>
          </div>
        </div>
      )}
      {explanation?.state === 'failed' && (
        <div
          data-approval-explain="failed"
          className="mt-2 flex items-start gap-2 text-xs leading-[1.45] text-fg-secondary"
        >
          <AlertCircle className="mt-0.5 size-3.5 shrink-0 opacity-70" aria-hidden="true" />
          <div>
            No explanation — {explanation.error || 'model timed out'}.{' '}
            {canExplain && (
              <button
                type="button"
                data-approval-explain-retry=""
                onClick={retryExplain}
                className="cursor-pointer underline underline-offset-2 hover:text-foreground"
              >
                Retry
              </button>
            )}
          </div>
        </div>
      )}
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <Button
          variant={pick === 1 ? 'outline' : 'default'}
          size="sm"
          className={cn(
            'pointer-coarse:h-11 pointer-coarse:flex-1',
            envName && pick !== 1 && 'bg-orange-600 text-white hover:bg-orange-700',
          )}
          disabled={busy || allowingPattern || turningEnvOff}
          onClick={() => decide('allow')}
        >
          Allow
        </Button>
        <Button
          size="sm"
          variant={pick === 1 ? 'default' : 'outline'}
          className="pointer-coarse:h-11 pointer-coarse:flex-1"
          disabled={busy || allowingPattern || turningEnvOff}
          onClick={() => decide('deny')}
        >
          Deny
        </Button>
        {!explanation && uxSettings.explain_mode === 'off' && canExplain && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            data-approval-explain-ask=""
            className="text-fg-secondary pointer-coarse:h-11"
            onClick={retryExplain}
          >
            Explain
          </Button>
        )}
        {envName && allowPrefix && canAllowPattern && approval.risk !== 'destructive' && (
          <Button
            size="sm"
            variant="outline"
            disabled={busy || allowingPattern || turningEnvOff || isRemoteOwner}
            title={isRemoteOwner ? remotePressTooltip(owner) : undefined}
            onClick={() => void allowPatternForHour()}
          >
            {allowingPattern ? 'Allowing…' : `Allow \`${allowPrefix}\` in ${envName} for 1 h`}
          </Button>
        )}
        {envName && approval.session !== NIL_SESSION && (
          <Button
            size="sm"
            variant="outline"
            disabled={busy || allowingPattern || turningEnvOff}
            onClick={() => void turnEnvOff()}
          >
            {turningEnvOff ? 'Turning off…' : `Turn ${envName} off`}
          </Button>
        )}
        {offersAlwaysAsk(approval) && canMark && !marked && (
          <Button variant="ghost" size="sm" className="ml-auto text-fg-secondary pointer-coarse:h-11" onClick={() => void mark()}>
            {`Always ask for ${approval.tool}`}
          </Button>
        )}
      </div>
    </>
  )
  if (envName) {
    return (
      <DoubleCard
        ids={[approval.id]}
        anchor={approval.id}
        className="my-2 overflow-hidden rounded-xl border border-orange-600/70 bg-layer-1 text-sm dark:border-orange-500/70"
      >
        <div data-env-approval-band="" className={cn('flex flex-wrap items-center gap-1.5 px-4 py-1.5 text-xs font-semibold', ASK_ALL_BAND_CLASS)}>
          <span aria-hidden="true">◈</span>
          <span className="inline-flex flex-wrap items-center">
            {envNames.map((name, idx) => {
              const active = activeByName.get(name)
              return (
                <Fragment key={name}>
                  {idx > 0 && <span aria-hidden="true">,&nbsp;</span>}
                  <Link
                    to="/vault/environments/$name"
                    params={{ name }}
                    onClick={selectOwnerMachine}
                    className="hover:underline"
                  >
                    {active?.title || name}
                  </Link>
                </Fragment>
              )
            })}
          </span>
          <span aria-hidden="true">·</span>
          <span>{envRuleLabel}</span>
          <span className="ml-auto font-normal opacity-80">approvals: off does not skip this</span>
        </div>
        <div className="px-4 py-3">{body}</div>
      </DoubleCard>
    )
  }
  return (
    <DoubleCard ids={[approval.id]} anchor={approval.id} className="my-2 rounded-xl border border-warning-border bg-warning-bg px-4 py-3 text-sm">
      {body}
    </DoubleCard>
  )
})

/** Every pending approval across sessions, each with a link to its session. Batched secret-read approvals (>= 2) render as BatchApprovalCard; same-tool groups (>= min_group_size) render as ApprovalGroupCard. */
export function ApprovalsSheet({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange(open: boolean): void
}) {
  const pending = useApprovals((s) => s.pending)
  const { allBatches, now, sealBatch, settings } = useSecretApprovalBatches()
  const { allGroups, now: groupNow, settings: approvalUx } = useApprovalGroups()
  const hiddenIds = new Set<string>()
  for (const b of allBatches) for (const id of b.ids) hiddenIds.add(id)
  for (const g of allGroups) for (const m of g.members) if (m.outcome === 'pending') hiddenIds.add(m.approval.id)
  const unbatched = pending.filter((p) => !hiddenIds.has(p.id))
  // The sidebar keeps `list_sessions` warm; a chat the cache lacks is just "chat", never an id.
  const sessions = useQueryClient().getQueryData<SessionSummary[]>(queryKeys.sessions)
  const name = (id: string) => {
    const s = sessions?.find((x) => x.id === id)
    return s ? chatName(s) : 'chat'
  }
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="w-full overflow-y-auto sm:w-[480px] sm:max-w-[480px]">
        <SheetHeader>
          <SheetTitle>Pending approvals</SheetTitle>
          <SheetDescription>
            {pending.length === 0 ? 'Nothing is waiting.' : `${pending.length} waiting`}
          </SheetDescription>
        </SheetHeader>
        <div className="flex flex-col gap-4 px-4 pb-4">
          {allBatches.map((batch) => (
            <div key={batch.id}>
              <Link
                to="/c/$session"
                params={{ session: batch.rootSession }}
                onClick={() => onOpenChange(false)}
                className="text-xs text-fg-accent hover:underline"
              >
                open {name(batch.rootSession)}
              </Link>
              <BatchApprovalCard
                batch={batch}
                now={now}
                sessionTitle={name(batch.rootSession)}
                allowSessionRemember={settings.allow_session_remember}
                onSeal={sealBatch}
              />
            </div>
          ))}
          {allGroups.map((group) => (
            <div key={group.id}>
              <Link
                to="/c/$session"
                params={{ session: group.rootSession }}
                onClick={() => onOpenChange(false)}
                className="text-xs text-fg-accent hover:underline"
              >
                open {name(group.rootSession)}
              </Link>
              <ApprovalGroupCard
                group={group}
                now={groupNow}
                collapseAfter={approvalUx.collapse_after}
              />
            </div>
          ))}
          {unbatched.map((p) => (
            <div key={p.id}>
              <Link
                to="/c/$session"
                params={{ session: p.session }}
                onClick={() => onOpenChange(false)}
                className="text-xs text-fg-accent hover:underline"
              >
                open {name(p.session)}
              </Link>
              <ApprovalCard approval={p} />
            </div>
          ))}
        </div>
      </SheetContent>
    </Sheet>
  )
}
