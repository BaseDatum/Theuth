import { LoaderCircle } from 'lucide-react'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { lane1Count } from '@/components/attention/model'
import { ATTENTION_KEY } from '@/components/hud/queries'
import { LOCAL, LOCAL_NAME, useEngines } from '@/link/engines'
import { useOutbox } from '@/lib/outbox'
import { isIos } from '@/lib/platform'
import { POPOUT } from '@/lib/popout'
import { cn } from '@/lib/utils'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import type { ConnState } from '@/rpc/client'
import { useApprovals, useAsks, useSecretRequests } from '@/store/approvals'
import { useConnection } from '@/store/connection'
import { scope as engineScope } from '@/store/engine-scope'
import { rate, useEventRate } from '@/store/event-rate'
import { type Notice, useNotices } from '@/store/notices'
import { useRelaunch } from '@/store/relaunch'
import { useEngineUpdating } from '@/store/update-window'
import { DOT_BG, type Dot, KIND_TAG, dotOf, liveState } from './model'

/**
 * Design 248 §7: status bar "needs you" count = lane-1 (`stopped`) count from the active engine's
 * cached attention list, falling back to live pending approvals + asks + secrets when the list has not loaded yet.
 */
export function useNeedsYou(): number {
  const approvals = useApprovals((s) => s.pending.length)
  const asks = useAsks((s) => s.pending.length)
  const secrets = useSecretRequests((s) => s.pending.length)
  const activeEngine = useEngines((s) => s.active)
  const cached = useSyncExternalStore(
    (cb) => engineScope(activeEngine).qc.getQueryCache().subscribe(cb),
    () => engineScope(activeEngine).qc.getQueryData<AttentionItem[]>(ATTENTION_KEY),
    () => undefined,
  )
  if (cached !== undefined) return lane1Count(cached)
  return approvals + asks + secrets
}

/** The visible time the local engine may be down before the status line offers Relaunch: what the startup screen's grace was (176 U3). */
export const RELAUNCH_AFTER_MS = 10_000

/**
 * `true` once `down` has held for `ms` of visible time: the clock runs only while the page is shown (a hidden window
 * or a backgrounded phone does not count; it starts over when it is shown again) and starts over with each outage.
 */
function useDownFor(down: boolean, ms: number): boolean {
  const [due, setDue] = useState(false)
  useEffect(() => {
    if (!down) {
      setDue(false)
      return
    }
    let timer: number | undefined
    const clear = () => {
      window.clearTimeout(timer)
      timer = undefined
    }
    const arm = () => {
      if (timer === undefined && document.visibilityState !== 'hidden') timer = window.setTimeout(() => setDue(true), ms)
    }
    const onShow = () => (document.visibilityState === 'hidden' ? clear() : arm())
    arm()
    document.addEventListener('visibilitychange', onShow)
    window.addEventListener('pageshow', onShow)
    return () => {
      clear()
      document.removeEventListener('visibilitychange', onShow)
      window.removeEventListener('pageshow', onShow)
    }
  }, [down, ms])
  return due
}

/** The way back for a dead local daemon: the startup screen's Relaunch (desktop) or Retry (iOS: re-join the embedded engine). */
export type RelaunchOffer = { label: 'Relaunch' | 'Reconnect'; run(): void }

export type EngineStatus = {
  name: string
  /** What the bar shows: the client's state, overruled by `liveState` when frames are still arriving. */
  state: ConnState
  retryAt: number | null
  attempt: number
  retryNow(): void
  buckets: number[]
  rate: number
  needsYou: number
  dot: Dot
  /** Only the local engine (never a link engine or a pop-out), and only once it has been down `RELAUNCH_AFTER_MS`. */
  relaunch: RelaunchOffer | null
  /** The engine is inside an update window (the owner pressed Update on it): its socket is down on purpose, so it reads as connecting, never as lost. */
  updating: boolean
}

/**
 * The active engine as the bar shows it. Link engines dial through the same `RpcClient` backoff, so one source.
 * `state` is live (§4): read at render against the client's last inbound frame; `useStatusClock` re-renders every
 * second while the client is not `open`, so the evidence ageing out (or arriving) shows within a second.
 */
export function useEngineStatus(): EngineStatus {
  const active = useEngines((s) => s.active)
  const listed = useEngines((s) => {
    const row = s.engines.find((h) => h.id === s.active)
    return row ? ((row.kind === 'mesh' && row.meshName) || row.name) : undefined
  })
  const info = useConnection((s) => s.info?.name)
  const raw = useConnection((s) => s.state)
  const client = useConnection((s) => s.client)
  const retryAt = useConnection((s) => s.retryAt)
  const attempt = useConnection((s) => s.attempt)
  const retryNow = useConnection((s) => s.retryNow)
  const buckets = useEventRate((s) => s.buckets)
  const needsYou = useNeedsYou()
  const r = rate(buckets)
  const name = info ?? listed ?? (active === LOCAL ? LOCAL_NAME : 'Node')
  const updating = useEngineUpdating(active)
  const live = liveState(raw, client?.lastRx ?? Number.NEGATIVE_INFINITY, Date.now())
  const state = updating && live !== 'open' ? 'connecting' : live
  const run = useRelaunch((s) => s.run)
  const local = active === LOCAL && POPOUT === null && run !== null && !updating
  const stale = useDownFor(local && state !== 'open', RELAUNCH_AFTER_MS)
  const ios = isIos()
  const relaunch: RelaunchOffer | null = local && stale && state !== 'open' ? { label: ios ? 'Reconnect' : 'Relaunch', run: () => run(ios ? 'join' : 'relaunch') } : null
  return { name, state, retryAt, attempt, retryNow, buckets, rate: r, needsYou, dot: dotOf(state, needsYou, r), relaunch, updating }
}

/**
 * The bar's one clock: closes the event-rate second, expires the slot's notice and re-renders, once a second. Store
 * changes re-render their own readers; the forced render is only for what reads `Date.now()` at render: the reconnect
 * countdown and the live state (§4) while the client is not `open`. So an idle, connected bar does not repaint every
 * second. A hidden window skips the tick: the next visible one catches up (`roll` closes the silent seconds).
 * `engine`: false for the guest bar, which has no connection.
 */
export function useStatusClock(engine = true): void {
  const [, setTick] = useState(0)
  const retryAt = useConnection((s) => s.retryAt)
  const state = useConnection((s) => s.state)
  const counting = useRef(false)
  counting.current = engine && (retryAt !== null || state !== 'open')
  useEffect(() => {
    const id = window.setInterval(() => {
      if (document.visibilityState === 'hidden') return
      const t = Date.now()
      if (engine) useEventRate.getState().roll(t)
      useNotices.getState().expire(t)
      if (counting.current) setTick((n) => n + 1)
    }, 1_000)
    return () => clearInterval(id)
  }, [engine])
  // A notice's lifetime ends on time, not on the next whole-second tick.
  const expiresAt = useNotices((s) => s.current?.expiresAt ?? null)
  useEffect(() => {
    if (expiresAt === null) return
    const id = window.setTimeout(() => useNotices.getState().expire(), Math.max(0, expiresAt - Date.now()))
    return () => clearTimeout(id)
  }, [expiresAt])
}

/** The slot's notice, held a moment after it leaves so it can fade. */
export function useShownNotice(): { notice: Notice | null; leaving: boolean } {
  const current = useNotices((s) => s.current)
  const [held, setHeld] = useState<Notice | null>(current)
  useEffect(() => {
    if (current) {
      setHeld(current)
      return
    }
    const id = window.setTimeout(() => setHeld(null), 200)
    return () => clearTimeout(id)
  }, [current])
  return { notice: current ?? held, leaving: !current && held !== null }
}

export function StatusDot({ dot, small = false }: { dot: Dot; small?: boolean }) {
  return (
    <span
      aria-hidden
      data-tone={dot.tone}
      data-pulse={dot.pulse || undefined}
      className={cn('status-dot inline-block aspect-square shrink-0 rounded-full', small ? 'size-[5px]' : 'size-[7px]', DOT_BG[dot.tone])}
    />
  )
}

/** Writes waiting for the connection (`lib/outbox`); nothing when none wait. */
export function QueuedChip() {
  const n = useOutbox((s) => s.held.length)
  if (n === 0) return null
  return (
    <span data-queued className="shrink-0 text-fg-secondary">
      <span className="font-mono">{n}</span> queued
    </span>
  )
}

export function KindTag({ kind }: { kind: Notice['kind'] }) {
  const tag = KIND_TAG[kind]
  return (
    <span className={cn('inline-flex h-[14px] shrink-0 items-center gap-0.5 rounded-full px-1.5 text-[10px] leading-none font-medium', tag.className)}>
      {kind === 'progress' && <LoaderCircle aria-hidden className="size-2.5 animate-spin motion-reduce:animate-none" />}
      {tag.label}
    </span>
  )
}

/** Runs an action and settles its notice: acting on a sticky notice dismisses it. */
export function act(notice: Notice, a: NonNullable<Notice['action']>): void {
  a.onClick()
  useNotices.getState().dismiss(notice.id)
}

/** The × on a sticky notice: its `cancel` runs (an offer's "Not now" records the answer), then it is dismissed. */
export function closeNotice(notice: Notice): void {
  notice.cancel?.onClick()
  useNotices.getState().dismiss(notice.id)
}
