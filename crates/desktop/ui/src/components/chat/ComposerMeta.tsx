import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Check, Images, Scissors, ScrollText, Shield, ShieldCheck, ShieldOff } from 'lucide-react'
import { COMPOSER_ICON, COMPOSER_ICON_BOX, COMPOSER_ICON_STROKE } from './composer-icons'
import { useEffect, useState } from 'react'
import { useIsMobile } from '@/hooks/use-mobile'
import { notify as toast } from '@/lib/notify'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { useMesh } from '@/components/tasks/queries'
import { useTileHost } from '@/components/tiles/host'
import { openMemoryTile } from '@/components/tiles/open'
import { useSubscriptionLimits } from '@/lib/costs/queries'
import { useDraftTarget, useDrafts } from '@/lib/drafts'
import { forEngine } from '@/lib/engine-call'
import { fmtBytes } from '@/lib/files'
import { approvalsOff } from '@/lib/header'
import type { LogIndexStatus } from '@/lib/logIndex'
import { useTouchLayout } from '@/lib/mobile'
import { costTitle, costTotal, moneyParts } from '@/lib/money'
import { engineLabel, ownerUnreachable, routed, useOwnerOffline } from '@/lib/owner'
import { openTabInActivePane } from '@/lib/panes'
import { realModel } from '@/lib/remote-model'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { Capability, useQuerySupport } from '@/rpc/capabilities'
import { RpcError } from '@/rpc/client'
import type { CompactStyle, CostBucket, MemoryMode, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useApprovals } from '@/store/approvals'
import { sessionCaps } from '@/lib/sessionCaps'
import { useConnection } from '@/store/connection'
import { useSessionField } from '@/store/sessions'
import { type ApprovalLevel, type ApprovalsChoice, applyApprovalsChanged, approvalsChoice, setApprovalsLevel, shieldFallback } from './approvals-level'
import { type AlwaysAskScope, alwaysAskEntries, alwaysAskSummary, alwaysAskWhere, useAlwaysAsk } from '@/lib/always-ask'
import { useToolsSheet } from './tools-sheet'
import { type ContextReading, isTailReading, type TailContextReading, useContextReading } from './ContextMeter'
import { MemoryPanel } from './MemoryPanel'
import { useModels, usePlacement } from './ModelMenu'
import { memoryRequirements } from './requirements'
import { compactWith, contextCommand } from './slash'
import { useCost } from './CostPill'
import {
  formatLimitGlance,
  isAgyHarness,
  type LimitGlance,
  type LimitPace,
  type LimitTone,
  type PaceTone,
  pickRelevantWindow,
  resolveModelProvider,
  resolveSubscriptionLimit,
  subscriptionLimitRowId,
} from './subscription-limit'

export { formatLimitGlance, pickRelevantWindow }

/**
 * The composer strip's cost: one ballpark figure, `~` always (it is a glance, the dialog has the exact sum). Whole units
 * from 1 up (`1.62` → `~$2`, `44.09` → `~$44`), cents only below (`~$0.38`). `null`: nothing priced, or mixed currencies
 * (they do not add up; the strip shows nothing and the dialog keeps the split).
 */
export function costBallpark(value: number, prefix = '$'): string {
  return value >= 1 ? `~${prefix}${Math.round(value)}` : `~${prefix}${value.toFixed(2)}`
}

/** `costBallpark` of a `session_cost` bucket, with the exact total for the tooltip. */
export function costGlance(bucket: CostBucket): { short: string; exact: string } | null {
  const t = costTotal(bucket)
  if (!t) return null
  const { prefix, value } = moneyParts(t.money)
  const exact = `${t.approx ? '~' : ''}${prefix}${value.toFixed(2)}`
  return { short: costBallpark(value, prefix), exact }
}

const ktok = (n: number) => `${Math.round(n / 1000)}k`

/** What the composer's top row shows: the binding subscription usage limit or the cost glance. */
export type MetaData =
  | { cost: { short: string; exact: string; title: string }; limit?: undefined }
  | { limit: LimitGlance; cost?: undefined }

/** The context meter's reading of `session` (its memory mode from `list_sessions`): the context button's ring and popover. */
function useSessionContext(session: string | null | undefined): {
  reading: ContextReading | null
  memory: SessionSummary['memory'] | undefined
} {
  const canSessions = useQuerySupport(['list_sessions'])
  const api = useApi()
  const sessions = useQuery({ queryKey: queryKeys.sessions, queryFn: () => api.list_sessions(), enabled: canSessions && !!session })
  const memory = sessions.data?.find((s) => s.id === session)?.memory
  const reading = useContextReading(session ?? '', memory)
  return { reading, memory }
}

const SUB_STALE = 60_000
const AGY_KICK_INTERVAL_MS = 5 * 60_000
const AGY_SETTLE_MS = 4_000

/**
 * The composer's top-right glance for `session`: the binding subscription usage limit when the session's active
 * model routes through a subscription (or `agy` CLI harness) with usable window data, else `~$44` from `session_cost`
 * (`useCost`), or `null` when there is nothing to show (no session: the new-chat draft; nothing priced and no limit).
 */
export function useComposerMeta(session: string | null | undefined): MetaData | null {
  const cost = useCost(session ?? '')
  const api = useApi()
  const info = useConnection((s) => s.info)
  const mesh = useMesh()
  const where = usePlacement(session ?? null)
  const canSessions = useQuerySupport(['list_sessions'])
  const sessions = useQuery({ queryKey: queryKeys.sessions, queryFn: () => api.list_sessions(), enabled: canSessions && !!session })
  const sessionModel = useSessionField(session ?? '', 'model')
  const sliceAgent = useSessionField(session ?? '', 'agent')
  const harnessModel = useSessionField(session ?? '', 'harnessModel')
  const watching = useSessionField(session ?? '', 'kind') === 'observed'
  const active = !!session
  const sessionRow = active ? sessions.data?.find((r) => r.id === session) : undefined
  const effectiveAgent = sliceAgent ?? sessionRow?.agent ?? null
  const node = where.node
  const agySession = active && !watching && !node && isAgyHarness(effectiveAgent)
  const native = active && ((!effectiveAgent && !watching) || node)
  const modelId =
    active && where.machine
      ? realModel(node ? harnessModel : sessionModel, where.names)
      : (active ? sessionModel : undefined) ?? info?.default_model
  const models = useModels(session ?? null, native)

  const engine = where.engine
  const selfId = mesh.data?.self_id ?? ''
  const remote = engine !== null && engine !== '' && engine !== selfId
  const agyNodeName = effectiveAgent?.includes('@') ? effectiveAgent.slice(effectiveAgent.indexOf('@') + 1).trim().toLowerCase() : ''
  const agyNodePeer = agyNodeName ? mesh.data?.peers.find((p) => p.name.trim().toLowerCase() === agyNodeName) : undefined
  const limitEngine = agySession ? (sessionRow?.remote_engine || agyNodePeer?.id || where.engine) : engine
  const limitRemote = limitEngine !== null && limitEngine !== '' && limitEngine !== selfId
  const canEngineCall = useQuerySupport(['engine_call'])
  const canLogins = useQuerySupport(['list_logins'])
  const canProviders = useQuerySupport(['list_providers'])
  const canLimitsRefresh = useQuerySupport(['usage_limits_refresh'])
  const queriesEnabled = native && where.settled

  const logins = useQuery({
    queryKey: remote ? [...queryKeys.logins, engine] : queryKeys.logins,
    queryFn: () => (remote ? forEngine(api, engine, selfId).list_logins() : api.list_logins()),
    enabled: queriesEnabled && (remote ? canEngineCall : canLogins),
    staleTime: SUB_STALE,
    refetchOnWindowFocus: false,
    retry: false,
  })
  const providers = useQuery({
    queryKey: remote ? [...queryKeys.providers, engine] : queryKeys.providers,
    queryFn: () => (remote ? forEngine(api, engine, selfId).list_providers() : api.list_providers()),
    enabled: queriesEnabled && (remote ? canEngineCall : canProviders),
    staleTime: SUB_STALE,
    refetchOnWindowFocus: false,
    retry: false,
  })

  const provider = queriesEnabled ? resolveModelProvider(modelId, models) : null
  const providersReady = provider === 'opencode-go' || (remote ? providers.data !== undefined : !canProviders || providers.data !== undefined)
  const wantRowId = agySession
    ? where.settled
      ? 'agy:cli'
      : null
    : queriesEnabled && providersReady
      ? subscriptionLimitRowId(provider, logins.data, providers.data)
      : null
  const limits = useSubscriptionLimits(wantRowId !== null, limitRemote ? limitEngine : null, selfId)
  const hasAgyRow = !!limits.data?.providers.some((p) => p.id === 'agy:cli' || p.provider === 'agy')
  const refetchLimits = limits.refetch

  // Keep the owning engine's rate-limited agy quota poller aware while an agy chat is open.
  useEffect(() => {
    if (!agySession || !where.settled) return
    if (limitRemote ? !canEngineCall : !canLimitsRefresh) return
    let settle: ReturnType<typeof setTimeout> | undefined
    const kick = () => {
      const target = limitRemote && limitEngine ? forEngine(api, limitEngine, selfId) : api
      void target.usage_limits_refresh('agy').catch(() => undefined)
    }
    kick()
    if (!hasAgyRow) {
      settle = setTimeout(() => void refetchLimits(), AGY_SETTLE_MS)
    }
    const timer = setInterval(kick, AGY_KICK_INTERVAL_MS)
    return () => {
      clearInterval(timer)
      if (settle) clearTimeout(settle)
    }
  }, [agySession, where.settled, limitRemote, limitEngine, selfId, api, canEngineCall, canLimitsRefresh, hasAgyRow, refetchLimits])

  if (!session) return null
  const costInfo = cost ? costGlance(cost.total) : null
  if (wantRowId && limits.data) {
    const now = Math.max(Date.now(), limits.data.generated_at_ms)
    const agyModel = harnessModel?.trim() || (sessionModel && sessionModel !== effectiveAgent ? sessionModel : null)
    const limit = resolveSubscriptionLimit({
      agent: agySession ? effectiveAgent : null,
      modelId: agySession ? agyModel : modelId,
      models,
      logins: logins.data,
      providers: providers.data,
      limits: limits.data,
      now,
      cost: costInfo,
    })
    if (limit) return { limit }
  }
  if (!cost || !costInfo) return null
  return { cost: { ...costInfo, title: [costInfo.exact, costTitle(cost.total)].filter(Boolean).join('\n') } }
}

const LIMIT_TONE: Record<LimitTone, string> = {
  ok: 'hover:text-fg-secondary',
  warn: 'text-warning hover:text-warning/85',
  limited: 'text-danger font-medium hover:text-danger/85',
}

export const PACE_BAR_WIDTH_PX = 46
export const PACE_BAR_HEIGHT_PX = 5
export const PACE_TICK_WIDTH_PX = 1.5
export const PACE_TICK_HEIGHT_PX = 5

const PACE_FILL: Record<PaceTone, string> = {
  muted: 'bg-fg-tertiary',
  amber: 'bg-[var(--share-amber)]',
  red: 'bg-danger',
}

const PACE_TEXT: Record<PaceTone, string> = {
  muted: 'text-fg-tertiary hover:text-fg-secondary',
  amber: 'text-[var(--share-amber)] hover:opacity-85',
  red: 'text-danger font-medium hover:text-danger/85',
}

/**
 * Compact pace bar (~46x5 px) for subscription usage: filled to `pace.used`, with an internal vertical tick
 * (never taller than the bar) at `pace.elapsed`.
 */
export function UsagePaceBar({ pace }: { pace: LimitPace }) {
  const fillPct = Math.round(Math.min(1, Math.max(0, pace.used)) * 1000) / 10
  const tickLeftPx = +(Math.min(1, Math.max(0, pace.elapsed)) * (PACE_BAR_WIDTH_PX - PACE_TICK_WIDTH_PX)).toFixed(2)
  return (
    <span
      data-pace-bar=""
      aria-hidden="true"
      className="relative inline-block shrink-0 overflow-hidden rounded-full bg-foreground/15"
      style={{ width: `${PACE_BAR_WIDTH_PX}px`, height: `${PACE_BAR_HEIGHT_PX}px` }}
    >
      <span
        data-pace-fill=""
        className={cn('block h-full rounded-full', PACE_FILL[pace.tone])}
        style={{ width: `${fillPct}%` }}
      />
      <span
        data-pace-tick=""
        className="pointer-events-none absolute top-0 bg-foreground/80"
        style={{
          left: `${tickLeftPx}px`,
          width: `${PACE_TICK_WIDTH_PX}px`,
          height: `${PACE_TICK_HEIGHT_PX}px`,
          boxShadow: '-1px 0 0 0 var(--bg-elevated), 1px 0 0 0 var(--bg-elevated)',
        }}
      />
    </span>
  )
}

/**
 * The thin row inside the top of the composer box, above the text: the binding subscription usage limit (pace bar + `%`
 * when the window period is known, else compact text fallback) or `~$44`, right-aligned, subdued, borderless (the model
 * picker is on the bar, left of talk/mic/send; the context reading is the bar's context button). Clicking a limit opens
 * the Costs view; clicking a price opens `CostDialog`.
 * `hidden` (a voice note recording): the row keeps its height, empty, so the box does not jump.
 */
export function ComposerMeta({ session, meta, hidden = false }: { session: string; meta: MetaData; hidden?: boolean }) {
  const navigate = useNavigate()
  const isMobile = useIsMobile()
  const openCosts = () => {
    if (!isMobile && openTabInActivePane({ kind: 'view', path: '/costs', title: 'Costs' }) !== null) return
    void navigate({ to: '/costs' })
  }
  return (
    <div data-composer-meta="" aria-hidden={hidden || undefined} className={cn('flex h-3 items-center justify-end gap-2 px-1 text-[11px] leading-3 text-fg-tertiary tabular-nums', hidden && 'invisible')}>
      {meta.limit ? (
        meta.limit.pace ? (
          <button
            type="button"
            data-meta="limit"
            data-limit-tone={meta.limit.tone}
            data-pace-tone={meta.limit.pace.tone}
            tabIndex={hidden ? -1 : undefined}
            className={cn(
              'inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
              PACE_TEXT[meta.limit.pace.tone],
            )}
            title={meta.limit.title}
            aria-label={meta.limit.ariaLabel}
            onClick={openCosts}
          >
            <UsagePaceBar pace={meta.limit.pace} />
            <span data-pace-pct="">{meta.limit.pace.pctText}</span>
          </button>
        ) : (
          <button
            type="button"
            data-meta="limit"
            data-limit-tone={meta.limit.tone}
            tabIndex={hidden ? -1 : undefined}
            className={cn('rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring/50', LIMIT_TONE[meta.limit.tone])}
            title={meta.limit.title}
            aria-label={meta.limit.ariaLabel}
            onClick={openCosts}
          >
            {meta.limit.text}
          </button>
        )
      ) : (
        <button
          type="button"
          data-meta="cost"
          tabIndex={hidden ? -1 : undefined}
          className="rounded-sm outline-none hover:text-fg-secondary focus-visible:ring-2 focus-visible:ring-ring/50"
          title={meta.cost.title}
          aria-label={`Cost ${meta.cost.exact}`}
          onClick={() => window.dispatchEvent(new CustomEvent('theuth:open-cost', { detail: { session } }))}
        >
          {meta.cost.short}
        </button>
      )}
    </div>
  )
}

export type ShieldState = 'on' | 'off' | 'waiting'

/** The shield's state: a pending approval of this chat outranks the level; else off or on (asks). */
export function shieldState(waiting: number, off: boolean): ShieldState {
  return waiting > 0 ? 'waiting' : off ? 'off' : 'on'
}

const SHIELD = {
  on: { icon: ShieldCheck, tone: 'text-fg-tertiary', label: 'Approvals on: asks before risky tools' },
  off: { icon: ShieldOff, tone: 'text-danger', label: 'Approvals off: runs freely' },
  waiting: { icon: Shield, tone: 'text-danger motion-safe:animate-pulse', label: 'Waiting on your approval' },
} as const

/**
 * The shield and its popover, without data: the state's icon (muted shield-check, carnelian struck shield, filled carnelian and
 * pulsing while an approval waits), and the levels the engine has (`approvalsChoice`). `waiting` puts a jump row first.
 * 219 §6.1: `alwaysAsk` tools that ask even with approvals off add a line that opens the chat's Tools sheet.
 */
export function ApprovalShieldView({
  state,
  choice,
  waiting,
  alwaysAsk = [],
  onPick,
  onJump,
  onAlwaysAsk,
  open,
  onOpenChange,
}: {
  state: ShieldState
  choice: ApprovalsChoice
  waiting: number
  /** 219 §6.1: the entries that ask even with approvals off, with where each is set. */
  alwaysAsk?: { entry: string; scope: AlwaysAskScope }[]
  onPick(level: ApprovalLevel): void
  onJump(): void
  onAlwaysAsk?(): void
  open?: boolean
  onOpenChange?(open: boolean): void
}) {
  const { icon: Icon, tone, label: plain } = SHIELD[state]
  const summary = alwaysAskSummary(alwaysAsk.map((a) => a.entry))
  const label = state === 'off' && alwaysAsk.length > 0 ? `Approvals off · always ask: ${summary}` : plain
  return (
    <ResponsivePopover
      open={open}
      onOpenChange={onOpenChange}
      side="top"
      align="start"
      title="Approvals for this chat"
      popoverClassName="w-64 p-1 text-[13px]"
      sheetClassName="text-[13px]"
      trigger={
        <button
          type="button"
          data-shield={state}
          aria-label={label}
          title={label}
          className={cn(COMPOSER_ICON_BOX, 'grid place-items-center outline-none hover:bg-foreground/6 focus-visible:ring-2 focus-visible:ring-ring/50', tone)}
        >
          <Icon className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} fill={state === 'waiting' ? 'currentColor' : 'none'} />
        </button>
      }
    >
      {waiting > 0 && (
        <button type="button" data-level="jump" className="flex w-full items-center rounded-md px-2 py-1.5 text-left text-danger hover:bg-foreground/6 pointer-coarse:min-h-11" onClick={onJump}>
          {waiting} waiting: jump to it
        </button>
      )}
      <div className="px-2 pt-1.5 pb-1 text-[11px] text-fg-tertiary">Approvals for this chat{choice.note ? ` · ${choice.note}` : ''}</div>
      <div role="radiogroup" aria-label="Approvals for this chat">
        {choice.options.map((o) => (
          <button
            key={o.value}
            type="button"
            role="radio"
            aria-checked={choice.value === o.value}
            data-level={o.value}
            disabled={choice.disabled}
            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left hover:bg-foreground/6 disabled:pointer-events-none disabled:opacity-50 pointer-coarse:min-h-11"
            onClick={() => onPick(o.value)}
          >
            <Check className={cn('size-3.5 shrink-0', choice.value !== o.value && 'invisible')} />
            <span className="min-w-0 flex-1 break-words md:truncate">{o.long}</span>
          </button>
        ))}
      </div>
      {alwaysAsk.length > 0 && (
        <button type="button" data-level="always-ask" className="flex w-full flex-col items-start rounded-md px-2 py-1.5 text-left hover:bg-foreground/6 pointer-coarse:min-h-11" onClick={onAlwaysAsk}>
          <span className="break-words">Always ask: {summary}</span>
          <span data-always-ask-where="" className="text-[11px] text-fg-tertiary">{alwaysAskWhere(alwaysAsk)}</span>
        </button>
      )}
    </ResponsivePopover>
  )
}

/** Scroll the transcript to the approval card `id` (`data-prompt-card`, set by `ApprovalCard`). */
export function jumpToPrompt(id: string): boolean {
  const el = document.querySelector(`[data-prompt-card="${CSS.escape(id)}"]`)
  if (!el) return false
  const reduced = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
  el.scrollIntoView({ block: 'center', behavior: reduced ? 'auto' : 'smooth' })
  return true
}

/**
 * Left of the composer bar, after the MCP button: this chat's approval level at a glance. Reads `get_approvals`
 * through the owner like the ⋯ menu (same query prefix, so either setter refreshes both) and sets it with the same RPC
 * (`setApprovalsLevel`, routed through the owner).
 */
export function ApprovalShield({ session, targetEngine }: { session: string | null; targetEngine?: string | null }) {
  const canApprovals = useQuerySupport(['get_approvals'])
  const canEngineCall = useQuerySupport(['engine_call'])
  const canSessions = useQuerySupport(['list_sessions'])
  const api = useApi()
  const queryClient = useQueryClient()
  const info = useConnection((s) => s.info)
  const [open, setOpen] = useState(false)
  const mesh = useMesh()
  const draftEngineStore = useDraftTarget((s) => s.engine)
  const draftEngine = !session ? (targetEngine !== undefined ? targetEngine : draftEngineStore) : null
  const remoteDraft = draftEngine !== null && draftEngine !== '' && draftEngine !== mesh.data?.self_id
  const effective = useQuery({
    // 183 §12.2: a session's reading is its owner's alone (kept current by `ApprovalsChanged`), never keyed on this
    // engine's own switch.
    queryKey: session
      ? ['approvals', session]
      : remoteDraft
        ? ['approvals', null, draftEngine]
        : ['approvals', null, info?.approvals?.global],
    queryFn: () => (remoteDraft ? forEngine(api, draftEngine, mesh.data?.self_id ?? '').get_approvals(null) : api.get_approvals(session)),
    enabled: remoteDraft ? canEngineCall : canApprovals,
    retry: false,
  })
  const sessions = useQuery({ queryKey: queryKeys.sessions, queryFn: () => api.list_sessions(), enabled: canSessions && !!session })
  const row = session ? sessions.data?.find((s) => s.id === session) : undefined
  const parked = useOwnerOffline((s) => (session ? s.by[session] !== undefined : false))
  const waitingIds = useApprovals((s) => (session ? s.pending.filter((p) => p.session === session).map((p) => p.id).join('\n') : ''))
  const waiting = waitingIds ? waitingIds.split('\n') : []
  const pending = useDrafts((s) => s.settings.approvals)
  const base = session ? effective.data : (effective.data ?? (remoteDraft ? undefined : info?.approvals ?? undefined))
  const reading = !session && base ? { ...base, session: pending ?? base.global, pin: pending ?? undefined } : base
  const owner = session
    ? row && !row.here
      ? engineLabel(row.owner, mesh.data?.peers)
      : undefined
    : remoteDraft
      ? engineLabel(draftEngine, mesh.data?.peers)
      : undefined
  const ownerId = session ? row?.owner : remoteDraft ? draftEngine : undefined
  const choice = approvalsChoice({
    owner,
    offline: parked || (ownerId !== undefined && mesh.data?.peers.find((p) => p.id === ownerId)?.reachable === false) || !!ownerUnreachable(effective.error),
    oldOwner: owner !== undefined && effective.error instanceof RpcError && effective.error.code === -32601,
    approvals: reading,
  })
  const own = shieldFallback({ session, here: row?.here, remoteDraft, own: info?.approvals ?? null })
  const state = shieldState(waiting.length, approvalsOff(reading, own))
  const pick = (level: ApprovalLevel) => {
    setOpen(false)
    if (!session) {
      useDrafts.getState().setSettings({ approvals: level === 'default' ? null : level === 'on' })
      return
    }
    void routed(session, () => setApprovalsLevel(api, session, level, effective.data?.global))
      .then((state) => state && applyApprovalsChanged(queryClient, { session, state }))
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : String(e)))
  }
  const jump = () => {
    setOpen(false)
    if (waiting[0] && !jumpToPrompt(waiting[0])) toast.message('The approval card is not in this view')
  }
  const alwaysAsk = alwaysAskEntries(useAlwaysAsk(session ?? ''))
  const openTools = () => {
    setOpen(false)
    useToolsSheet.getState().show(session ?? '')
  }
  return <ApprovalShieldView state={state} choice={choice} waiting={waiting.length} alwaysAsk={alwaysAsk} onPick={pick} onJump={jump} onAlwaysAsk={openTools} open={open} onOpenChange={setOpen} />
}

/** The ring's tone for epochs: muted, then warning from 80 % and danger from 95 % of the window. */
export function contextTone(pct: number | null): string {
  return pct === null || pct < 80 ? 'text-fg-tertiary' : pct < 95 ? 'text-warning' : 'text-danger'
}

/** Tail ring tone for Fractal / Log: muted below the low mark, normal from the low mark up (never warning/danger). */
export function tailTone(tailBytes: number, tailLow: number | null, tailHigh: number | null): string {
  if (tailHigh === null || tailHigh <= 0 || tailLow === null || tailBytes <= 0) return 'text-fg-tertiary'
  return tailBytes < tailLow ? 'text-fg-tertiary' : 'text-fg-secondary'
}

const kbRound = (bytes: number): number => Math.round(bytes / 1000)

/** Verbatim tail size formatted for the popover and tooltip: `24 / 64 KB`, or `24 KB` when the high mark is unknown. */
export function formatTail(tailBytes: number, tailHigh: number | null): string {
  if (tailHigh !== null && tailHigh > 0) return `${kbRound(tailBytes)} / ${kbRound(tailHigh)} KB`
  return `${kbRound(tailBytes)} KB`
}

/** Log index status text for the popover: `ready`, `building 42 %`, `rebuilding 42 %`, `off`, `error`. */
export function formatLogIndexState(status: Pick<LogIndexStatus, 'state' | 'percent'>): string {
  switch (status.state) {
    case 'ready':
      return 'ready'
    case 'building':
      return `building ${status.percent} %`
    case 'rebuilding':
      return `rebuilding ${status.percent} %`
    case 'off':
      return 'off'
    case 'error':
      return 'error'
  }
}

const RING = 2 * Math.PI * 8

/** A faint full circle with the used fraction drawn over it clockwise from 12 o'clock (`pct`, clamped to 0–100). */
export function ContextRing({ pct, className }: { pct: number | null; className?: string }) {
  const used = Math.min(100, Math.max(0, pct ?? 0)) / 100
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={COMPOSER_ICON_STROKE} strokeLinecap="round" aria-hidden className={className}>
      <circle cx="12" cy="12" r="8" opacity={0.28} />
      {used > 0 && <circle data-ring-used="" cx="12" cy="12" r="8" strokeDasharray={`${used * RING} ${RING}`} transform="rotate(-90 12 12)" />}
    </svg>
  )
}

type CompactPick = Exclude<CompactStyle, 'clear'>

/** A popover row: one compaction style, trim/compact, the context picker, clearing the conversation, or opening the context panel. */
export type ContextAction = { compact: CompactPick } | '/compact' | '/shake' | '/clear' | 'open-panel'

const COMPACT_STYLES: readonly { style: CompactPick; icon: typeof ScrollText; does: string }[] = [
  { style: 'snap', icon: Images, does: 'keep older turns as images' },
  { style: 'cut', icon: Scissors, does: 'drop older turns, keep the recent ones' },
  { style: 'summary', icon: ScrollText, does: 'fold older turns into a summary' },
]

/** How long a first tap on Clear stays armed before it disarms itself. */
export const CLEAR_CONFIRM_MS = 4000

const ROW = 'flex min-h-9 w-full flex-col items-start justify-center rounded-md px-2 py-1.5 text-left pointer-coarse:min-h-11'

function ClearRow({
  canClear,
  clearWhy,
  armed,
  onArm,
  onClear,
}: {
  canClear: boolean
  clearWhy: string | null
  armed: boolean
  onArm(): void
  onClear(): void
}) {
  return (
    <button
      type="button"
      data-context-action="/clear"
      data-confirm={armed || undefined}
      disabled={!canClear}
      title={clearWhy ?? undefined}
      className={cn(ROW, 'disabled:pointer-events-none disabled:opacity-45', armed ? 'bg-danger text-primary-foreground hover:bg-danger/90' : 'hover:bg-foreground/6')}
      onClick={() => canClear && (armed ? onClear() : onArm())}
    >
      <span className={cn('font-medium', !armed && 'text-danger')}>{armed ? 'Tap again to clear' : 'Clear'}</span>
      <span className={cn('text-[11px]', armed ? 'text-primary-foreground/85' : 'text-fg-tertiary')}>
        {!canClear ? clearWhy : armed ? 'This drops the whole conversation' : "Drop the conversation, keep this chat's settings"}
      </span>
    </button>
  )
}

/**
 * The popover's rows for epochs. Compact carries one icon button per style; Clear arms on the first tap (danger-filled,
 * "Tap again to clear") and only the second within `CLEAR_CONFIRM_MS` clears. Mounted with the popover's content, so
 * closing the popover disarms it too; using another row disarms it.
 */
function ContextActions({ onAction, agent, hasSession = true }: { onAction(action: ContextAction): void; agent?: string | null; hasSession?: boolean }) {
  const caps = sessionCaps(agent)
  const noSession = hasSession ? null : 'Available once the chat starts'
  const compactWhy = noSession ?? caps.why('compact')
  const shakeWhy = noSession ?? caps.why('contextItems')
  const clearWhy = noSession ?? caps.why('clear')
  const canCompact = hasSession && caps.can('compact')
  const canShake = hasSession && caps.can('contextItems')
  const canClear = hasSession && caps.can('clear')
  const [hint, setHint] = useState<CompactPick | null>(null)
  const [armed, setArmed] = useState(false)
  const touchLabels = useTouchLayout()
  useEffect(() => {
    if (!armed) return
    const t = setTimeout(() => setArmed(false), CLEAR_CONFIRM_MS)
    return () => clearTimeout(t)
  }, [armed])
  const run = (action: ContextAction) => {
    setArmed(false)
    onAction(action)
  }
  const hinted = COMPACT_STYLES.find((s) => s.style === hint)
  return (
    <>
      {touchLabels ? (
        <div data-context-row="compact" className="flex w-full flex-col gap-1 rounded-md px-2 pt-0.5 pb-1.5">
          <div className="flex items-baseline justify-between gap-2">
            <span className="font-medium">Compact</span>
            {!canCompact && (
              <span data-compact-caption="" className="truncate text-[11px] text-fg-tertiary">
                {compactWhy}
              </span>
            )}
          </div>
          <div className="flex flex-col gap-0.5">
            {COMPACT_STYLES.map(({ style, icon: Icon, does }) => (
              <button
                key={style}
                type="button"
                data-compact-style={style}
                disabled={!canCompact}
                aria-label={`Compact: ${style} — ${does}`}
                title={canCompact ? `Compact: ${style} — ${does}` : (compactWhy ?? undefined)}
                className="flex min-h-11 w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left text-fg-secondary outline-none hover:bg-foreground/6 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-40"
                onClick={() => canCompact && run({ compact: style })}
              >
                <Icon className="size-4 shrink-0" aria-hidden />
                <span className="min-w-0 flex-1">
                  <span className="block font-medium text-foreground">{`${style[0]!.toUpperCase()}${style.slice(1)}`}</span>
                  <span className="block text-[11px] text-fg-tertiary">{does}</span>
                </span>
              </button>
            ))}
          </div>
        </div>
      ) : (
        <div data-context-row="compact" className="flex w-full flex-col rounded-md px-2 pt-0.5 pb-1.5">
          <div className="flex items-center gap-0.5">
            <span className="flex-1 font-medium">Compact</span>
            {COMPACT_STYLES.map(({ style, icon: Icon, does }) => (
              <button
                key={style}
                type="button"
                data-compact-style={style}
                disabled={!canCompact}
                aria-label={`Compact: ${style} — ${does}`}
                title={canCompact ? `Compact: ${style} — ${does}` : (compactWhy ?? undefined)}
                className="grid size-9 shrink-0 place-items-center rounded-md text-fg-secondary outline-none hover:bg-foreground/6 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-40"
                onMouseEnter={() => setHint(style)}
                onMouseLeave={() => setHint(null)}
                onFocus={() => setHint(style)}
                onBlur={() => setHint(null)}
                onClick={() => canCompact && run({ compact: style })}
              >
                <Icon className="size-4" aria-hidden />
              </button>
            ))}
          </div>
          <span data-compact-caption="" className="truncate text-[11px] text-fg-tertiary">
            {!canCompact ? compactWhy : hinted ? `${hinted.style[0]!.toUpperCase()}${hinted.style.slice(1)} — ${hinted.does}` : 'Fold older turns: snap, cut or summary'}
          </span>
        </div>
      )}
      <button
        type="button"
        data-context-action="/shake"
        disabled={!canShake}
        title={shakeWhy ?? undefined}
        className={cn(ROW, 'hover:bg-foreground/6 disabled:pointer-events-none disabled:opacity-45')}
        onClick={() => canShake && run('/shake')}
      >
        <span className="font-medium">Shake…</span>
        <span className="text-[11px] text-fg-tertiary">{canShake ? 'Pick what to drop: tool output, files, images' : shakeWhy}</span>
      </button>
      <ClearRow canClear={canClear} clearWhy={clearWhy} armed={armed} onArm={() => setArmed(true)} onClear={() => run('/clear')} />
    </>
  )
}

/** The popover's actions for Fractal and Log sessions: Trim now, Open context panel, and Clear (hides epochs compact styles). */
function TailContextActions({
  mode,
  onAction,
  agent,
  hasSession = true,
}: {
  mode: 'endless' | 'log'
  onAction(action: ContextAction): void
  agent?: string | null
  hasSession?: boolean
}) {
  const caps = sessionCaps(agent)
  const noSession = hasSession ? null : 'Available once the chat starts'
  const compactWhy = noSession ?? caps.why('compact')
  const panelWhy = noSession ?? caps.why('sessionMemory')
  const clearWhy = noSession ?? caps.why('clear')
  const canCompact = hasSession && caps.can('compact')
  const canPanel = hasSession && caps.can('sessionMemory')
  const canClear = hasSession && caps.can('clear')
  const [armed, setArmed] = useState(false)
  useEffect(() => {
    if (!armed) return
    const t = setTimeout(() => setArmed(false), CLEAR_CONFIRM_MS)
    return () => clearTimeout(t)
  }, [armed])
  const run = (action: ContextAction) => {
    setArmed(false)
    onAction(action)
  }
  return (
    <>
      <button
        type="button"
        data-context-action="/compact"
        disabled={!canCompact}
        title={compactWhy ?? undefined}
        className={cn(ROW, 'hover:bg-foreground/6 disabled:pointer-events-none disabled:opacity-45')}
        onClick={() => canCompact && run('/compact')}
      >
        <span className="font-medium">Trim now</span>
        <span className="text-[11px] text-fg-tertiary">{canCompact ? 'Cut the verbatim tail back to the low mark' : compactWhy}</span>
      </button>
      <button
        type="button"
        data-context-action="open-panel"
        disabled={!canPanel}
        title={panelWhy ?? undefined}
        className={cn(ROW, 'hover:bg-foreground/6 disabled:pointer-events-none disabled:opacity-45')}
        onClick={() => canPanel && run('open-panel')}
      >
        <span className="font-medium">Open context panel</span>
        <span className="text-[11px] text-fg-tertiary">
          {canPanel ? (mode === 'log' ? 'Inspect markers, tail and settings' : 'Inspect view, recall and settings') : panelWhy}
        </span>
      </button>
      <ClearRow canClear={canClear} clearWhy={clearWhy} armed={armed} onArm={() => setArmed(true)} onClear={() => run('/clear')} />
    </>
  )
}

function TailStatsRows({ reading, tone }: { reading: TailContextReading; tone: string }) {
  const pct = reading.pct
  const hasHigh = reading.tailHigh !== null && reading.tailHigh > 0
  const hasLowTick = hasHigh && reading.tailLow !== null && reading.tailLow > 0 && reading.tailLow < reading.tailHigh!
  return (
    <div className="flex flex-col gap-1 px-2 pt-1 pb-1.5 text-xs">
      <div data-context-row="tail" className="flex flex-col gap-1">
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-fg-tertiary">Tail</span>
          <span className="tabular-nums text-fg-secondary">{formatTail(reading.tailBytes, reading.tailHigh)}</span>
        </div>
        {hasHigh && (
          <div
            role="meter"
            aria-label="Tail fill"
            aria-valuemin={0}
            aria-valuemax={reading.tailHigh ?? undefined}
            aria-valuenow={reading.tailBytes}
            className="relative h-1 overflow-hidden rounded-full bg-foreground/10"
          >
            <div className={cn('h-full rounded-full bg-current', tone)} style={{ width: `${Math.min(100, Math.max(0, pct ?? 0))}%` }} />
            {hasLowTick && (
              <span
                data-tail-low-mark=""
                className="absolute inset-y-0 w-px bg-fg-tertiary/80"
                style={{ left: `${(reading.tailLow! / reading.tailHigh!) * 100}%` }}
              />
            )}
          </div>
        )}
      </div>
      <div data-context-row="trims" className="flex items-baseline justify-between gap-2">
        <span className="text-fg-tertiary">Trims so far</span>
        <span className="tabular-nums text-fg-secondary">{reading.generation}</span>
      </div>
      {reading.mode === 'log' ? (
        <>
          <div data-context-row="markers" className="flex items-baseline justify-between gap-2">
            <span className="text-fg-tertiary">Markers</span>
            <span className="tabular-nums text-fg-secondary">{reading.viewLines}</span>
          </div>
          {reading.logStatus && (
            <div data-context-row="log-index" className="flex items-baseline justify-between gap-2">
              <span className="text-fg-tertiary">Log index</span>
              <span className="tabular-nums text-fg-secondary">{formatLogIndexState(reading.logStatus)}</span>
            </div>
          )}
        </>
      ) : (
        <div data-context-row="view" className="flex items-baseline justify-between gap-2">
          <span className="text-fg-tertiary">View</span>
          <span className="tabular-nums text-fg-secondary">
            {reading.viewLines} {reading.viewLines === 1 ? 'line' : 'lines'} · {fmtBytes(reading.viewBytes)}
          </span>
        </div>
      )}
    </div>
  )
}

/** The popover's content body, shared by `ContextButtonView` and static render tests. */
export function ContextPopoverBody({
  reading,
  mode,
  onAction,
  agent,
  hasSession = true,
}: {
  reading: ContextReading | null
  mode?: MemoryMode
  onAction(action: ContextAction): void
  agent?: string | null
  hasSession?: boolean
}) {
  const tail = isTailReading(reading) ? reading : null
  const effectiveMode = tail?.mode ?? (mode === 'endless' || mode === 'log' ? mode : 'epochs')
  if (effectiveMode === 'endless' || effectiveMode === 'log') {
    const tone = tail ? tailTone(tail.tailBytes, tail.tailLow, tail.tailHigh) : 'text-fg-tertiary'
    return (
      <>
        <div data-context-mode={effectiveMode} className="flex items-baseline justify-between gap-2 px-2 pt-1.5 font-medium">
          <span>{effectiveMode === 'log' ? 'Log' : 'Fractal'}</span>
          {tail && tail.pct !== null && <span className="truncate text-[11px] font-normal text-fg-tertiary tabular-nums">{tail.pct}%</span>}
        </div>
        {tail && <TailStatsRows reading={tail} tone={tone} />}
        <div className="my-1 border-t border-border-subtle" />
        <TailContextActions mode={effectiveMode} onAction={onAction} agent={agent} hasSession={hasSession} />
      </>
    )
  }
  const epochs = reading && !isTailReading(reading) ? reading : null
  const pct = epochs?.pct ?? null
  const tone = contextTone(pct)
  return (
    <>
      <div className="flex items-baseline justify-between gap-2 px-2 pt-1.5 font-medium">
        <span>Context</span>
        {epochs && (
          <span className="truncate text-[11px] font-normal text-fg-tertiary tabular-nums">
            {epochs.estimated && '≈ '}
            {ktok(epochs.used)}
            {epochs.limit > 0 && ` of ${ktok(epochs.limit)}`}
            {pct !== null && ` · ${pct}%`}
          </span>
        )}
      </div>
      <div className="mx-2 mt-2 mb-1.5 h-1 overflow-hidden rounded-full bg-foreground/10">
        <div className={cn('h-full rounded-full bg-current', tone === 'text-fg-tertiary' ? 'text-fg-secondary' : tone)} style={{ width: `${Math.min(100, Math.max(0, pct ?? 0))}%` }} />
      </div>
      <ContextActions onAction={onAction} agent={agent} hasSession={hasSession} />
    </>
  )
}

/**
 * The context button and its popover, without data:
 * - Epochs: fill ring (muted, warning from 80 %, danger from 95 %) + `<used> of <window> · N%`, compact by style, shake, clear.
 * - Fractal / Log: verbatim tail fill ring (muted below low mark, normal up to/past high mark — no alarm tones) + mode header,
 *   tail/trims/markers-or-view/log-index rows, Trim now, Open context panel, and clear.
 */
export function ContextButtonView({
  reading,
  mode,
  onAction,
  agent,
  hasSession = true,
  open,
  onOpenChange,
}: {
  reading: ContextReading | null
  mode?: MemoryMode
  onAction(action: ContextAction): void
  agent?: string | null
  hasSession?: boolean
  open?: boolean
  onOpenChange?(open: boolean): void
}) {
  const tail = isTailReading(reading) ? reading : null
  const effectiveMode = tail?.mode ?? (mode === 'endless' || mode === 'log' ? mode : 'epochs')
  const pct = reading?.pct ?? null
  const tone =
    effectiveMode === 'endless' || effectiveMode === 'log'
      ? tail
        ? tailTone(tail.tailBytes, tail.tailLow, tail.tailHigh)
        : 'text-fg-tertiary'
      : contextTone(pct)
  const label =
    effectiveMode === 'endless' || effectiveMode === 'log'
      ? (() => {
          const name = effectiveMode === 'log' ? 'Log' : 'Fractal'
          if (!tail) return `${name} context`
          return tail.pct !== null
            ? `${name} · Tail ${formatTail(tail.tailBytes, tail.tailHigh)} (${tail.pct}%)`
            : `${name} · Tail ${formatTail(tail.tailBytes, tail.tailHigh)}`
        })()
      : pct === null
        ? 'Context'
        : `Context ${pct}% used`
  return (
    <ResponsivePopover
      open={open}
      onOpenChange={onOpenChange}
      side="top"
      align="start"
      title="Context"
      popoverClassName="w-72 p-1 text-[13px]"
      sheetClassName="text-[13px]"
      trigger={
        <button
          type="button"
          data-context-button=""
          aria-label={label}
          title={label}
          className={cn(COMPOSER_ICON_BOX, 'grid place-items-center outline-none hover:bg-foreground/6 focus-visible:ring-2 focus-visible:ring-ring/50 data-[state=open]:bg-foreground/6', tone)}
        >
          <ContextRing pct={pct} className={COMPOSER_ICON} />
        </button>
      }
    >
      <ContextPopoverBody reading={reading} mode={mode} onAction={onAction} agent={agent} hasSession={hasSession} />
    </ResponsivePopover>
  )
}

/**
 * Between the MCP button and the shield: how full this chat's context (or verbatim tail in Fractal/Log) is
 * (`useContextReading`), and a popover running mode-appropriate actions (`/compact <style>`, `/shake`, `/clear` for
 * epochs; trim now, open context panel, `/clear` for Fractal/Log).
 */
export function ContextButton({ session }: { session: string | null }) {
  const api = useApi()
  const queryClient = useQueryClient()
  const host = useTileHost()
  const { reading, memory } = useSessionContext(session)
  const sessionAgent = useSessionField(session ?? '', 'agent')
  const draftAgent = useDrafts((s) => s.settings.create?.harness ?? null)
  const agent = session ? sessionAgent : draftAgent
  const [open, setOpen] = useState(false)
  const [panelOpen, setPanelOpen] = useState(false)
  const act = (action: ContextAction) => {
    setOpen(false)
    if (!session) return
    if (action === 'open-panel') {
      if (host !== null) void openMemoryTile(host)
      else setPanelOpen(true)
      return
    }
    if (action === '/compact') {
      void routed(session, () => api.compact(session, null))
        .then((res) => {
          if (res === undefined) return
          void queryClient.invalidateQueries({ queryKey: queryKeys.sessionMemory(session) })
          toast('Tail trimmed')
        })
        .catch((e: unknown) => toast.error(e instanceof Error ? e.message : String(e)))
      return
    }
    if (action === '/shake' || action === '/clear') contextCommand(api, session, action)
    else compactWith(api, session, action.compact)
  }
  return (
    <>
      <ContextButtonView
        reading={session ? reading : null}
        mode={session ? memory : undefined}
        hasSession={!!session}
        onAction={act}
        agent={agent}
        open={open}
        onOpenChange={setOpen}
      />
      {session && host === null && (
        <Capability required={memoryRequirements} hide>
          <MemoryPanel session={session} open={panelOpen} onOpenChange={setPanelOpen} />
        </Capability>
      )}
    </>
  )
}
